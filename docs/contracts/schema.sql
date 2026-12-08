-- SQLite 表结构草案（WAL 模式），M1 起建库。M0 恢复点使用按任务存放的文件备份及 journal.jsonl。
PRAGMA journal_mode = WAL;

CREATE TABLE sessions (id TEXT PRIMARY KEY, title TEXT, workspace TEXT NOT NULL,
  provider TEXT, model TEXT, created_at TEXT NOT NULL, updated_at TEXT NOT NULL);

CREATE TABLE messages (id TEXT PRIMARY KEY, session_id TEXT NOT NULL REFERENCES sessions(id),
  seq INTEGER NOT NULL, role TEXT NOT NULL, content_json TEXT NOT NULL,
  context_window_id TEXT NOT NULL, created_at TEXT NOT NULL, UNIQUE(session_id, seq));

CREATE TABLE events (id TEXT PRIMARY KEY, session_id TEXT NOT NULL, task_id TEXT,
  seq INTEGER NOT NULL, type TEXT NOT NULL, payload_json TEXT NOT NULL, ts TEXT NOT NULL);

CREATE TABLE tool_calls (id TEXT PRIMARY KEY, session_id TEXT NOT NULL, task_id TEXT NOT NULL,
  tool TEXT NOT NULL, args_json TEXT NOT NULL, provider_state_json TEXT,
  decision TEXT NOT NULL, status TEXT NOT NULL,
  result_kind TEXT, artifact_path TEXT, started_at TEXT, finished_at TEXT, error TEXT);

CREATE TABLE checkpoints (id TEXT PRIMARY KEY, task_id TEXT NOT NULL, path TEXT NOT NULL,
  op TEXT NOT NULL, backup_path TEXT, existed_before INTEGER NOT NULL, created_at TEXT NOT NULL,
  restored_at TEXT);

CREATE TABLE usage_records (id TEXT PRIMARY KEY, session_id TEXT NOT NULL, task_id TEXT,
  provider TEXT NOT NULL, model TEXT NOT NULL, input INTEGER, cached_input INTEGER,
  cache_write_input INTEGER, output INTEGER, reasoning_output INTEGER, total INTEGER,
  estimated_input INTEGER, created_at TEXT NOT NULL);

CREATE TABLE jobs (id TEXT PRIMARY KEY, kind TEXT NOT NULL, status TEXT NOT NULL,
  progress REAL, payload_json TEXT, result_json TEXT, error TEXT, created_at TEXT NOT NULL);

CREATE TABLE memories (id TEXT PRIMARY KEY, scope TEXT NOT NULL, content TEXT NOT NULL,
  status TEXT NOT NULL CHECK (status IN ('inbox','active','archived')),
  source TEXT NOT NULL, created_at TEXT NOT NULL, updated_at TEXT NOT NULL);
CREATE VIRTUAL TABLE memories_fts USING fts5(content, content='memories', content_rowid='rowid');
