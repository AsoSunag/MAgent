-- Week 7, day 2: task requirements (design decision 18). The projection's
-- copy of each task's effective requirements, a JSON array of requirement
-- texts such as ["net=internal", "region in (eu, fr)"], as task_created
-- recorded them. Every task before this migration requires nothing, which
-- is what replay folds for it too.
ALTER TABLE tasks ADD COLUMN requires TEXT NOT NULL DEFAULT '[]';
