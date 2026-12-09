-- Week 3, Day 1: pipelines. Cancelling a run cancels its open children, so
-- the board looks tasks up by parent. Blocked tasks are found by their deps
-- through json_each, which needs no index at this size.
CREATE INDEX tasks_by_parent ON tasks (parent);
