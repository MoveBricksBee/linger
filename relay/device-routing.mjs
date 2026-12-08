// A device lane never substitutes for the authenticated account identity.
export function deviceLane(userId, deviceId = '') {
  return deviceId ? '@device/' + Buffer.from(userId).toString('base64url') + '/' + deviceId : userId;
}
export function laneIdentity(key) {
  const match = /^@device\/([A-Za-z0-9_-]+)\/([A-Za-z0-9_-]{8,128})$/.exec(key);
  return match ? { userId: Buffer.from(match[1], 'base64url').toString(), deviceId: match[2] } : { userId: key, deviceId: '' };
}
export function deviceList(lanes, userId, now, offlineAfterMs) {
  return [...lanes].filter(([key]) => laneIdentity(key).userId === userId).map(([key, lane]) => ({
    id: laneIdentity(key).deviceId || 'legacy', name: lane.deviceName || (laneIdentity(key).deviceId ? 'Linger 电脑' : '旧版电脑'),
    online: lane.lastPullAt > 0 && now - lane.lastPullAt < offlineAfterMs, lastSeenAt: lane.lastPullAt,
  })).sort((a,b) => Number(b.online)-Number(a.online) || b.lastSeenAt-a.lastSeenAt);
}
export function selectDevice(lanes, userId, selected, now, offlineAfterMs) {
  const devices = deviceList(lanes,userId,now,offlineAfterMs);
  if (selected) {
    const item=devices.find(d=>d.id===selected);
    return item?.online ? { key:deviceLane(userId,selected==='legacy'?'':selected),devices } : { error:'selected_device_offline',devices };
  }
  const online=devices.filter(d=>d.online);
  if (online.length>1) return { error:'device_selection_required',devices };
  if (!online.length) return { error:'desktop offline',devices };
  return { key:deviceLane(userId,online[0].id==='legacy'?'':online[0].id),devices };
}
