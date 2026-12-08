/* Shared by the page and SW. Credentials never leave the identity stores. */
(function (host) {
  'use strict';
  const DATABASE = 'linger-mobile-accounts-v1';
  const STORES = ['meta', 'accounts', 'drafts', 'attachments', 'submissions', 'conflicts', 'bindings', 'intents'];
  const request = req => new Promise((resolve, reject) => { req.onsuccess = () => resolve(req.result); req.onerror = () => reject(req.error); });
  const uid = () => crypto.randomUUID?.() || Array.from(crypto.getRandomValues(new Uint8Array(16)), value => value.toString(16).padStart(2, '0')).join('');
  const recordKey = (scope, id) => JSON.stringify([scope, id]);
  class AccountStore {
    constructor(db) { this.db = db; this.durable = true; }
    static async open() {
      const req = indexedDB.open(DATABASE, 1);
      req.onupgradeneeded = () => {
        for (const name of STORES) {
          if (!req.result.objectStoreNames.contains(name)) {
            const store = req.result.createObjectStore(name, { keyPath: 'id' });
            if (!['meta', 'accounts'].includes(name)) store.createIndex('scope', 'scope');
          }
        }
      };
      return new AccountStore(await request(req));
    }
    async tx(names, mode, work) {
      const tx = this.db.transaction(names, mode);
      const done = new Promise((resolve, reject) => {
        tx.oncomplete = resolve;
        tx.onabort = () => reject(tx.error || Error('storage_transaction_aborted'));
        tx.onerror = () => {}; // onabort reports the transaction's final result.
      });
      const stores = Object.fromEntries(names.map(name => [name, tx.objectStore(name)]));
      let value;
      try { value = await work(stores); } catch (error) { try { tx.abort(); } catch {} await done.catch(() => {}); throw error; }
      await done; return value;
    }
    meta() { return this.tx(['meta'], 'readonly', async s => (await request(s.meta.get('identity'))) || { id: 'identity', schemaVersion: 1, revision: 0, activeAccountId: null, mode: 'account' }); }
    accounts() { return this.tx(['accounts'], 'readonly', s => request(s.accounts.getAll())); }
    async queueNoticeReceipt(receipt) {
      return this.tx(['meta'],'readwrite',async s=>{
        const saved=await request(s.meta.get('autonomy-receipts'));
        const rows=(saved?.rows||[]).filter(r=>r.id!==receipt.id&&Date.now()-r.displayedAt<7*86400000);
        rows.push(receipt);s.meta.put({id:'autonomy-receipts',rows:rows.slice(-256)});
      });
    }
    async noticeReceipts() { return (await this.get('meta','autonomy-receipts'))?.rows||[]; }
    async removeNoticeReceipt(id) {
      return this.tx(['meta'],'readwrite',async s=>{const saved=await request(s.meta.get('autonomy-receipts'));if(saved)s.meta.put({...saved,rows:saved.rows.filter(r=>r.id!==id)});});
    }
    async identity(expected, change, remove = null) {
      return this.tx(remove ? STORES : ['meta', 'accounts'], 'readwrite', async s => {
        const meta = (await request(s.meta.get('identity'))) || { id: 'identity', schemaVersion: 1, revision: 0, activeAccountId: null, mode: 'account' };
        if (expected !== null && meta.revision !== expected) throw Error('account_revision_conflict');
        const accounts = await request(s.accounts.getAll());
        const signature = () => JSON.stringify([meta.activeAccountId, meta.mode, meta.directToken || '', accounts.find(a => a.id === meta.activeAccountId)?.token || '']);
        const before = signature();
        meta.identityEpoch ??= meta.revision;
        change(meta, accounts);
        if (signature() !== before) meta.identityEpoch++;
        if (remove) {
          s.meta.delete('unread:' + remove.accountId);
          for (const name of STORES.filter(name => !['meta', 'accounts'].includes(name))) await new Promise((resolve, reject) => {
            const req = s[name].openCursor();
            req.onerror = () => reject(req.error);
            req.onsuccess = () => {
              const cursor = req.result; if (!cursor) { resolve(); return; }
              let partition; try { partition = JSON.parse(cursor.value.scope); } catch {}
              if (remove.userId && partition?.[0] === location.origin && partition[1] === remove.userId) cursor.delete();
              cursor.continue();
            };
          });
          const legacy = await request(s.meta.get('legacyArchive'));
          if (legacy && (remove.userId && legacy.ownerUserId === remove.userId || legacy.ownerAccountId === remove.accountId)) s.meta.delete('legacyArchive');
          if (remove.userId) {
            s.meta.delete('notify:' + remove.userId);
            const notification = await request(s.meta.get('pendingNotification'));
            if (notification?.userId === remove.userId) s.meta.delete('pendingNotification');
          }
        }
        meta.revision++;
        if (signature() === before) {
          const connection = await request(s.meta.get('connection'));
          if (connection) { connection.revision = meta.revision; s.meta.put(connection); }
        }
        await request(s.accounts.clear());
        for (const account of accounts) s.accounts.put(account);
        s.meta.put(meta);
        return { meta, accounts };
      });
    }
    get(name, id) { return this.tx([name], 'readonly', s => request(s[name].get(id))); }
    put(name, row) { return this.tx([name], 'readwrite', s => request(s[name].put(row))); }
    delete(name, id) { return this.tx([name], 'readwrite', s => request(s[name].delete(id))); }
    stageNotificationOpen(data) {
      return this.tx(['meta', 'intents'], 'readwrite', async ({ meta, intents }) => {
        let target = data;
        if (data.clickId) {
          target = await request(intents.get(data.notificationId));
          if (target?.clickId !== data.clickId) return false;
        }
        meta.put({ ...target, id: 'pendingNotification', createdAt: Date.now(), consent: false });
        return true;
      });
    }
    updatePendingNotification(expected, changes) {
      return this.tx(['meta'], 'readwrite', async ({ meta }) => {
        // A session can finish opening after a newer click has replaced its intent.
        const row = await request(meta.get('pendingNotification'));
        if (!row || row.notificationId !== expected.notificationId || row.clickId !== expected.clickId || row.createdAt !== expected.createdAt) return false;
        if (changes) meta.put({ ...row, ...changes });
        else meta.delete(row.id);
        return true;
      });
    }
    cacheUnread(account, row, revision) {
      return this.tx(['meta', 'accounts'], 'readwrite', async s => {
        const [meta, saved, previous] = await Promise.all([
          request(s.meta.get('identity')), request(s.accounts.get(account.id)), request(s.meta.get('unread:' + account.id)),
        ]);
        // Check and write atomically: a delayed read cannot recreate a removed
        // account's cache or overwrite a newer count after switching/relogin.
        if (meta?.revision !== revision || !saved || saved.token !== account.token || saved.userId !== account.userId
          || (saved.selectedDeviceId || '') !== (account.selectedDeviceId || '') || saved.status === 'reauth_required'
          || !Number.isSafeInteger(row.count) || row.count < 0 || (previous?.updatedAt || 0) > row.updatedAt) return false;
        s.meta.put({ ...row, id: 'unread:' + account.id, accountId: account.id });
        return true;
      });
    }
    partition(name, scope) { return this.tx([name], 'readonly', s => request(s[name].index('scope').getAll(scope))); }
    async saveDrafts(scope, entries, versions, tabId) {
      const binaryAttachments = !!this.binaryAttachments;
      const prepared = entries.map(([sessionId, draft]) => ({
        sessionId, base: versions.get(sessionId) || 0, text: draft.text || '', replyOriginId: draft.replyOriginId || null,
        review: draft.review || null,
        attachments: (draft.images || []).map(image => ({
          attachmentId: image.attachmentId || (image.attachmentId = uid()), name: image.name, mimeType: image.mimeType, data: image.data,
        })),
      }));
      let result;
      try { result = await this.tx(['meta', 'accounts', 'drafts', 'attachments', 'conflicts'], 'readwrite', async s => {
        const partition = JSON.parse(scope), accounts = await request(s.accounts.getAll());
        const meta = await request(s.meta.get('identity')), connection = await request(s.meta.get('connection'));
        const direct = meta?.mode === 'direct' && connection?.scope === scope;
        if (!direct && !accounts.some(account => account.userId === partition[1])) throw Error('account_removed: 原账号已移除，请导出未保存内容或明确丢弃');
        const saved = [], conflicts = [], cleared = [];
        for (const item of prepared) {
          const id = recordKey(scope, item.sessionId), old = await request(s.drafts.get(id));
          const attachmentIds = item.attachments.map(a => a.attachmentId);
          const same = old && old.text === item.text && (old.replyOriginId || null) === item.replyOriginId &&
            old.review?.id === item.review?.id && old.review?.workflow?.revision === item.review?.workflow?.revision &&
            JSON.stringify(old.attachmentIds) === JSON.stringify(attachmentIds);
          if (same) {
            saved.push([item.sessionId, old.revision]);
            if (old.deleted) cleared.push(item.sessionId);
            continue;
          }
          const next = { id, scope, sessionId: item.sessionId, text: item.text, replyOriginId: item.replyOriginId, attachmentIds, updatedAt: Date.now(), revision: (old?.revision || 0) + 1, sourceTabId: tabId };
          if (item.review) next.review = item.review;
          for (const { attachmentId, name, mimeType, data } of item.attachments) {
            const raw = atob(data || '');
            const bytes = new Uint8Array(raw.length);
            for (let i = 0; i < raw.length; i++) bytes[i] = raw.charCodeAt(i);
            await request(s.attachments.put({ id: recordKey(scope, attachmentId), scope, attachmentId, name, mimeType,
              size: bytes.length, createdAt: Date.now(), ...(binaryAttachments ? { bytes } : { blob: new Blob([bytes], { type: mimeType }) }) }));
          }
          if (old && old.revision !== item.base) {
            const conflict = { ...next, id: uid(), conflict: true };
            s.conflicts.put(conflict); conflicts.push(conflict.id);
            // Do not claim the remote revision as the base of our unsaved copy.
            continue;
          }
          // Keep the deletion version: removing the row would let a recreated
          // draft reuse revision 1 and accept an old tab's revision 1 as current.
          next.deleted = !next.text && !next.attachmentIds.length && !next.review;
          s.drafts.put(next);
          saved.push([item.sessionId, next.revision]);
          if (next.deleted) cleared.push(item.sessionId);
        }
        return { saved, conflicts, cleared };
      }); } catch (error) {
        // Some WebKit ports reject Blob cloning even though IndexedDB itself
        // works. Retry that atomic save once with exact bytes; keep old Blob
        // records readable and never downgrade a storage/quota failure.
        if (!binaryAttachments && error.name !== 'QuotaExceededError' && prepared.some(item => item.attachments.length) &&
            (error.name === 'DataCloneError' || /(?:Blob|File).*(?:stor|prepar|serial)/i.test(error.message || ''))) {
          this.binaryAttachments = true;
          return this.saveDrafts(scope, entries, versions, tabId);
        }
        throw error;
      }
      for (const [id, revision] of result.saved) versions.set(id, Math.max(versions.get(id) || 0, revision));
      return result;
    }
    async images(scope, ids, objectUrls) {
      const rows = await this.tx(['attachments'], 'readonly', async s => {
        const rows = []; for (const id of ids || []) rows.push(await request(s.attachments.get(recordKey(scope, id)))); return rows;
      });
      // A missing row must not silently turn a saved image prompt into a text
      // prompt. Validate the complete set before allocating any preview URLs.
      if (rows.some(row => !row || !row.blob && !row.bytes)) throw Error('attachment_content_missing');
      return Promise.all(rows.map(async row => {
        const blob = row.blob || new Blob([row.bytes], {type:row.mimeType});
        const bytes = new Uint8Array(await blob.arrayBuffer());
        let raw = ''; for (let i = 0; i < bytes.length; i += 8192) raw += String.fromCharCode(...bytes.subarray(i, i + 8192));
        const preview = URL.createObjectURL(blob); objectUrls?.add(preview);
        return { attachmentId: row.attachmentId, name: row.name, mimeType: row.mimeType, data: btoa(raw), preview };
      }));
    }
    async prepareSubmission(scope, body, tabId, versions, sourceDraftId, composerSnapshot) {
      const requestId = body.requestId || uid();
      const sessionId = body.sessionId || '__compose__';
      // The first reply belongs to the new session, but consumes the draft
      // from the creation sheet. Clear only the submitted revision.
      const draftId = sourceDraftId || sessionId;
      // Persist complete content before the caller is allowed to clear its UI.
      const tempVersions = new Map();
      const tempSession = '__submission__' + requestId;
      await this.saveDrafts(scope, [[tempSession, { text: body.text, images: body.images || [] }]], tempVersions, tabId);
      let originalId;
      let staleRetry = false;
      const clearedRevision = await this.tx(['drafts', 'submissions'], 'readwrite', async s => {
        const stored = await request(s.drafts.get(recordKey(scope, tempSession)));
        if (!stored) throw Error('submission_content_missing');
        const key = recordKey(scope, requestId);
        const old = await request(s.submissions.get(key));
        if (old) throw Error('submission_already_prepared');
        const createdAt = Date.now();
        const recovery = body.sessionId && !sessionId.startsWith('__') ? {
          recoverUntil: createdAt + 120000, retries: 0, afterId: body.afterId || '',
          ...(typeof body.queue === 'boolean' ? { queue: body.queue } : {}),
          ...(Number.isSafeInteger(body.expectedLifecycleRevision) ? { expectedLifecycleRevision: body.expectedLifecycleRevision } : {}),
        } : {};
        s.drafts.delete(stored.id);
        const draft = await request(s.drafts.get(recordKey(scope, draftId)));
        const sameContent = draft && String(draft.text || '').trim() === String(composerSnapshot?.text ?? body.text ?? '').trim() &&
          draft.review?.id === composerSnapshot?.review?.id && draft.review?.workflow?.revision === composerSnapshot?.review?.workflow?.revision &&
          JSON.stringify(draft.attachmentIds || []) === JSON.stringify(stored.attachmentIds || []);
        const origin = draftId === sessionId && (body.replyOriginId || sameContent && draft.replyOriginId);
        const previous = origin ? await request(s.submissions.get(recordKey(scope, origin))) : null;
        const rejected = previous?.sessionId === sessionId && previous.state === 'rejected';
        if (rejected && previous.retryRequestId || body.retryRejected && (!rejected || previous.text !== body.text ||
            JSON.stringify(previous.attachmentIds || []) !== JSON.stringify(stored.attachmentIds || []))) {
          staleRetry = true;
          return versions.get(draftId) || 0;
        }
        // A receipt or another tab can complete recovery between the tap and this transaction.
        const reusable = previous?.sessionId === sessionId && (['accepted','queued'].includes(previous.state) ||
          ['prepared','unknown'].includes(previous.state) && (previous.failedAt || previous.readFirst));
        if (reusable) {
          originalId = previous.requestId;
          if (previous.failedAt && ['prepared','unknown'].includes(previous.state)) s.submissions.put({ ...previous, recoverUntil: createdAt + 120000, retries: 0, nextRetryAt: 0,
            readFirst: true, failedAt: 0, failureReason: '', restoreHandled: false });
        } else {
          s.submissions.put({ id: key, scope, requestId, sessionId, text: body.text || '', attachmentIds: stored.attachmentIds,
            ...(composerSnapshot?.review && { review: composerSnapshot.review, instruction: composerSnapshot.text }),
            state: 'prepared', createdAt, revision: 1, sourceTabId: tabId, ...recovery });
          if (rejected) {
            // Retire the rejected notice together with its replacement. Other
            // tabs must observe one retry even if they tap the old notice.
            s.submissions.put({ ...previous, retryRequestId: requestId, noticeDismissed: true, revision: previous.revision + 1 });
          }
        }
        const ownsDraft = !body.retryRejected || draft?.replyOriginId === origin;
        if (!draft || ownsDraft && sameContent && draft.revision === (versions.get(draftId) || 0)) {
          const revision = Math.max(draft?.revision || 0, versions.get(draftId) || 0) + 1;
          s.drafts.put({ ...draft, id: recordKey(scope, draftId), scope, sessionId: draftId, text: '', review: null, attachmentIds: [], replyOriginId: null, deleted: true, revision, sourceTabId: tabId, updatedAt: Date.now() });
          return revision;
        }
        return versions.get(draftId) || 0;
      });
      if (staleRetry) throw Error('原消息状态已变化，请刷新会话后核对');
      versions.set(draftId, clearedRevision);
      return originalId || requestId;
    }
    async submissionResult(scope, requestId, state, result = {}) {
      return this.tx(['submissions', 'drafts'], 'readwrite', async s => {
        const id = recordKey(scope, requestId), row = await request(s.submissions.get(id));
        // Positive acceptance is authoritative even when a delayed HTTP error
        // or a local retirement was recorded first. Never downgrade it later.
        if (!row || row.state === 'accepted' || ['cancelled', 'rejected'].includes(row.state) && state !== 'accepted') return { state: row?.state };
        let clearedRevision;
        if (result.pending && !result.deliveryUnknown || state === 'queued') row.acknowledged = true;
        if (row.state !== 'queued' || state !== 'unknown' || result.deliveryUnknown && result.pending) row.state = state;
        row.lastCheckedAt = Date.now(); row.revision++;
        if (result.id || result.deliveryId) row.deliveryId = result.deliveryId || result.id;
        if (state === 'rejected') row.failureReason = result.error || row.failureReason || '桌面拒绝了这条消息';
        if (state === 'accepted') {
          const draft = await request(s.drafts.get(recordKey(scope, row.sessionId)));
          if (draft?.replyOriginId === requestId) {
            clearedRevision = draft.revision + 1;
            s.drafts.put({ ...draft, replyOriginId: null, text: '', review: null, attachmentIds: [], deleted: true, revision: clearedRevision });
          }
          if (!row.recoverUntil || row.historyMatched) {
            row.text = ''; row.attachmentIds = [];
            delete row.review; delete row.instruction;
          }
        }
        s.submissions.put(row);
        return { state: row.state, sessionId: row.sessionId, clearedRevision };
      });
    }
    async confirmReplyEcho(scope, id, sessionId) {
      return this.tx(['submissions'], 'readwrite', async s => {
        const row = await request(s.submissions.get(recordKey(scope, id)));
        if (!row || row.sessionId !== sessionId || row.historyMatched) return false;
        row.historyMatched = true;
        if (row.state === 'accepted') {
          row.text = ''; row.attachmentIds = [];
          delete row.review; delete row.instruction;
        }
        s.submissions.put(row);
        return row.state === 'accepted';
      });
    }
    async claimReplyRetry(scope, id, sessionId) {
      return this.tx(['submissions'], 'readwrite', async s => {
        const row = await request(s.submissions.get(recordKey(scope, id))), now = Date.now();
        if (!row || row.sessionId !== sessionId || !(row.recoverUntil > now) || row.failedAt ||
            row.acknowledged || !['prepared', 'unknown'].includes(row.state) ||
            (row.retries || 0) >= 2 || row.nextRetryAt > now) return false;
        row.retries = (row.retries || 0) + 1;
        row.nextRetryAt = now + 5000;
        s.submissions.put(row);
        return true;
      });
    }
    async failReply(scope, id, sessionId, reason, restore) {
      return this.tx(['submissions', 'drafts'], 'readwrite', async s => {
        const row = await request(s.submissions.get(recordKey(scope, id)));
        if (!row || row.sessionId !== sessionId || row.retryRequestId || ['accepted', 'queued', 'cancelled'].includes(row.state)) return { state: row?.state };
        row.failedAt ||= Date.now();
        row.failureReason = reason;
        let revision;
        if (restore && !row.restoreHandled) {
          const draftId = recordKey(scope, sessionId), draft = await request(s.drafts.get(draftId));
          if (!draft || draft.deleted || !draft.text && !draft.attachmentIds?.length && !draft.review) {
            revision = (draft?.revision || 0) + 1;
            s.drafts.put({ ...draft, id: draftId, scope, sessionId, text: row.review ? row.instruction : row.text,
              review: row.review || null, attachmentIds: row.attachmentIds,
              replyOriginId: id, deleted: false, updatedAt: Date.now(), revision, sourceTabId: row.sourceTabId });
          }
        }
        row.restoreHandled = true;
        s.submissions.put(row);
        return { state: row.state, revision };
      });
    }
    async gc(scope) {
      return this.tx(['drafts', 'conflicts', 'submissions', 'attachments'], 'readwrite', async s => {
        const references = new Set();
        for (const name of ['drafts', 'conflicts', 'submissions']) for (const row of await request(s[name].index('scope').getAll(scope))) for (const id of row.attachmentIds || []) references.add(id);
        for (const row of await request(s.attachments.index('scope').getAll(scope))) if (!references.has(row.attachmentId)) s.attachments.delete(row.id);
      });
    }
    async dismissSubmissionNotice(scope, requestId, sessionId) {
      return this.tx(['submissions'], 'readwrite', async s => {
        const row = await request(s.submissions.get(recordKey(scope, requestId)));
        if (!row || row.sessionId !== sessionId) return;
        row.noticeDismissed = true; row.revision++;
        s.submissions.put(row);
      });
    }
    async removeUser(userId) {
      return this.tx(['drafts', 'conflicts', 'submissions', 'attachments', 'bindings', 'intents'], 'readwrite', async s => {
        for (const name of Object.keys(s)) for (const row of await request(s[name].getAll())) {
          let partition; try { partition = JSON.parse(row.scope); } catch { continue; }
          if (partition[0] === location.origin && partition[1] === userId) s[name].delete(row.id);
        }
      });
    }
  }
  // Explicitly selected fallback. It can hold an identity for reading, but it
  // cannot satisfy the durable-send contract or impersonate a saved account.
  class VolatileAccountStore extends AccountStore {
    constructor() { super(null); this.durable = false; this.rows = new Map(STORES.map(name => [name, new Map()])); }
    async tx(names, mode, work) {
      const before = mode === 'readwrite' ? structuredClone(this.rows) : null;
      const response = run => { const req = {}; queueMicrotask(() => { try { req.result = run(); req.onsuccess?.(); } catch (error) { req.error = error; req.onerror?.(); } }); return req; };
      const tables = Object.fromEntries(names.map(name => {
        const rows = this.rows.get(name);
        return [name, {
          get: id => response(() => structuredClone(rows.get(id))),
          getAll: () => response(() => structuredClone([...rows.values()])),
          put: row => response(() => { rows.set(row.id, structuredClone(row)); return row.id; }),
          delete: id => response(() => rows.delete(id)),
          clear: () => response(() => rows.clear()),
          index: () => ({ getAll: scope => response(() => structuredClone([...rows.values()].filter(row => row.scope === scope))) }),
          openCursor() {
            const req = {}, items = [...rows.values()]; let index = 0;
            const next = () => queueMicrotask(() => { const value = items[index++]; req.result = value ? { value, delete: () => rows.delete(value.id), continue: next } : null; req.onsuccess?.(); });
            next(); return req;
          },
        }];
      }));
      try { return await work(tables); } catch (error) { if (before) this.rows = before; throw error; }
    }
    async saveDrafts(scope, entries) {
      if (entries.some(([, row]) => row.text || row.images?.length || row.review)) throw Object.assign(Error('临时只读会话无法持久保存草稿，暂未发送或切换'), { localDraft: true });
      return { saved: [], conflicts: [], cleared: [] };
    }
  }
  host.LingerAccountStore = { AccountStore, VolatileAccountStore, DATABASE, recordKey, uid };
})(globalThis);
