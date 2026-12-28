import assert from 'node:assert/strict';
import {readFileSync} from 'node:fs';
import test from 'node:test';

const root = new URL('../src-tauri/', import.meta.url);

test('background job commands are scoped to the local main webview', () => {
  const config = JSON.parse(readFileSync(new URL('tauri.conf.json', root), 'utf8'));
  const capability = config.app.security.capabilities.find(item => item.identifier === 'main-jobs');
  assert.ok(capability, 'main-jobs capability is registered');
  assert.equal(capability.local, true);
  assert.deepEqual(capability.webviews, ['main']);
  assert.deepEqual(capability.permissions, ['manage-background-jobs', 'manage-scheduled-jobs']);

  const permission = readFileSync(new URL('permissions/jobs.toml', root), 'utf8');
  assert.match(permission, /identifier\s*=\s*"manage-background-jobs"/u);
  const commands = permission.match(/commands\.allow\s*=\s*(\[[^\]]*\])/su);
  assert.ok(commands, 'permission declares an explicit command allowlist');
  assert.deepEqual(JSON.parse(commands[1]), [
    'read_background_jobs',
    'resume_background_job',
    'cancel_background_job',
    'emergency_stop_jobs',
  ]);
});

test('scheduled job commands have a separate local main-webview allowlist', () => {
  const config = JSON.parse(readFileSync(new URL('tauri.conf.json', root), 'utf8'));
  const capability = config.app.security.capabilities.find(item => item.identifier === 'main-jobs');
  assert.deepEqual(capability.webviews, ['main']);
  const permission = readFileSync(new URL('permissions/scheduled-jobs.toml', root), 'utf8');
  assert.match(permission, /identifier\s*=\s*"manage-scheduled-jobs"/u);
  const commands = permission.match(/commands\.allow\s*=\s*(\[[^\]]*\])/su);
  assert.ok(commands);
  assert.deepEqual(JSON.parse(commands[1]), [
    'read_scheduled_jobs',
    'create_scheduled_job',
    'set_scheduled_job_enabled',
    'delete_scheduled_job',
    'acknowledge_scheduled_job_missed',
  ]);
});
