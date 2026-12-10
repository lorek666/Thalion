-- SQLite 表结构（WAL 模式），M1 起建库。M0 恢复点使用按任务存放的文件备份及 journal.jsonl。
-- 2026-12-08 用户确认 D4–D8：events.payload_json 存整条事件（与评测 events.jsonl 同一行格式）；
-- tasks 表按 agent-loop.md 加入；memories_fts 用 trigram 分词；jobs.status 加 CHECK（同 jobs.md）。
-- M1 不做自动清理（D5）；恢复点仍按 30 天 / 1GB（ADR 0007）。迁移带版本号、只前进（D6）。
PRAGMA journal_mode = WAL;

CREATE TABLE sessions (id TEXT PRIMARY KEY, title TEXT, workspace TEXT NOT NULL,
  provider TEXT, model TEXT, created_at TEXT NOT NULL, updated_at TEXT NOT NULL);

CREATE TABLE messages (id TEXT PRIMARY KEY, session_id TEXT NOT NULL REFERENCES sessions(id),
  seq INTEGER NOT NULL, role TEXT NOT NULL, content_json TEXT NOT NULL,
  context_window_id TEXT NOT NULL, created_at TEXT NOT NULL, UNIQUE(session_id, seq));

CREATE TABLE events (id TEXT PRIMARY KEY, session_id TEXT NOT NULL, task_id TEXT,
  seq INTEGER NOT NULL, type TEXT NOT NULL, payload_json TEXT NOT NULL, ts TEXT NOT NULL);

CREATE TABLE tasks (id TEXT PRIMARY KEY, session_id TEXT NOT NULL REFERENCES sessions(id),
  user_message_id TEXT NOT NULL,
  status TEXT NOT NULL CHECK (status IN
    ('running','completed','limit_reached','cancelled','truncated','error')),
  outcome_detail TEXT, steps INTEGER NOT NULL DEFAULT 0,
  started_at TEXT NOT NULL, finished_at TEXT);

CREATE TABLE tool_calls (id TEXT PRIMARY KEY, session_id TEXT NOT NULL, task_id TEXT NOT NULL,
  tool TEXT NOT NULL, args_json TEXT NOT NULL, provider_state_json TEXT,
  decision TEXT NOT NULL, status TEXT NOT NULL,
  result_kind TEXT, artifact_path TEXT, started_at TEXT, finished_at TEXT, error TEXT);

CREATE TABLE checkpoints (id TEXT PRIMARY KEY, task_id TEXT NOT NULL, path TEXT NOT NULL,
  op TEXT NOT NULL, backup_path TEXT, existed_before INTEGER NOT NULL, created_at TEXT NOT NULL,
  restored_at TEXT);

CREATE TABLE usage_records (id TEXT PRIMARY KEY, session_id TEXT NOT NULL, task_id TEXT,
  turn INTEGER, provider TEXT NOT NULL, model TEXT NOT NULL, input INTEGER, cached_input INTEGER,
  cache_write_input INTEGER, output INTEGER, reasoning_output INTEGER, total INTEGER,
  estimated_input INTEGER, created_at TEXT NOT NULL);

-- D16（2026-12-08 定）：trace span 表，字段按 telemetry.md；不引入 OpenTelemetry 依赖。
CREATE TABLE spans (id TEXT PRIMARY KEY, session_id TEXT NOT NULL, task_id TEXT,
  parent_id TEXT, name TEXT NOT NULL, start_ts TEXT NOT NULL, end_ts TEXT,
  status TEXT NOT NULL, error_kind TEXT, tokens INTEGER, cache_hit INTEGER,
  attributes_json TEXT);

CREATE TABLE jobs (id TEXT PRIMARY KEY, kind TEXT NOT NULL,
  status TEXT NOT NULL CHECK (status IN
    ('queued','running','paused','succeeded','failed','cancelled')),
  progress REAL, payload_json TEXT, result_json TEXT, error TEXT, created_at TEXT NOT NULL);

CREATE TABLE memories (id TEXT PRIMARY KEY, scope TEXT NOT NULL, content TEXT NOT NULL,
  status TEXT NOT NULL CHECK (status IN ('inbox','active','archived')),
  source TEXT NOT NULL, created_at TEXT NOT NULL, updated_at TEXT NOT NULL);
CREATE VIRTUAL TABLE memories_fts USING fts5(content, content='memories', content_rowid='rowid', tokenize='trigram');

-- M2-T02a：只存显式选择。未知记录版本不回传、不覆盖。
CREATE TABLE ui_language_preference (
  id INTEGER PRIMARY KEY CHECK (id = 1),
  record_version INTEGER NOT NULL CHECK (record_version > 0),
  locale TEXT NOT NULL CHECK (record_version <> 1 OR locale IN ('en', 'zh-CN'))
) STRICT;

-- M2-T03c：保存本机随机引用，实际地址、型号和密钥均不进此表。
CREATE TABLE desktop_model_selection (
  id INTEGER PRIMARY KEY CHECK (id = 1),
  record_version INTEGER NOT NULL CHECK (record_version > 0),
  selection_ref BLOB NOT NULL CHECK (record_version <> 1 OR length(selection_ref) = 16)
) STRICT;
