'use strict';
const { test, before } = require('node:test');
const assert = require('node:assert/strict');
const { spawnSync } = require('node:child_process');
const { readArtifact } = require('./native-artifact.cjs');

let binary;
before(() => { binary = readArtifact(); });
const cases = [
  'source_without_content_has_no_valid_transfer',
  'old_signal_cannot_finish_a_new_summary',
  'saving_again_never_delivers_a_foreign_file',
  'waiting_task_can_be_cancelled_after_idle_poll',
  'active_tasks_outlive_the_history_page',
  'confirming_one_part_does_not_claim_completion',
  'in_flight_target_and_summary_are_not_cancellable',
  'explicit_retry_reaches_the_ledger_exactly_once',
];
for (const name of [...cases.map(n => 'continuity::' + n),
    'missing_summary_file', 'queued_summary_excludes_prior_turn',
    'modified_file_blocks_delayed_delivery', 'cancel_during_create']) {
  const id = 'session_handoff::tests::reliability::' + name;
  test(id, () => {
    const run = spawnSync(binary, [id, '--exact', '--nocapture'], {
      encoding: 'utf8', windowsHide: true, timeout: 8000,
    });
    if (run.error) throw run.error;
    const log = run.stdout + '\n' + run.stderr;
    assert.match(run.stdout, /running 1 test\b/, log);
    assert.equal(run.status, 0, log);
    assert.ok(run.stdout.includes('test ' + id + ' ... ok'), log);
    assert.match(run.stdout, /test result: ok\. 1 passed; 0 failed; 0 ignored/, log);
  });
}
