-- Week 2, T3.3: the approval gate. A task remembers who submitted its
-- result (the submitter can never approve it), and a rejected task carries
-- the reviewer's latest feedback back to the queue. Both are JSON, folded
-- from the log like every other column of tasks.
ALTER TABLE tasks ADD COLUMN submission TEXT;
ALTER TABLE tasks ADD COLUMN feedback TEXT;

-- Fill submission for results already in the log, as apply() now folds
-- them: who submitted (the event's actor), through which worker (the one
-- whose claim the result ended) and at which worker version. Nothing was
-- ever rejected before this migration, so feedback stays NULL and the
-- latest result_submitted of a task is its submission.
UPDATE tasks SET submission = (
    SELECT CASE
        WHEN json_extract(s.payload, '$.worker_version') IS NULL THEN
            json_object('by', json(s.actor),
                        'worker', json_extract(c.payload, '$.worker'))
        ELSE
            json_object('by', json(s.actor),
                        'worker', json_extract(c.payload, '$.worker'),
                        'worker_version', json_extract(s.payload, '$.worker_version'))
        END
    FROM events s
    JOIN events c
      ON c.stream = 'task'
     AND c.stream_id = s.stream_id
     AND c.kind = 'task_claimed'
     AND json_extract(c.payload, '$.lease') = json_extract(s.payload, '$.lease')
    WHERE s.stream = 'task'
      AND s.stream_id = tasks.id
      AND s.kind = 'result_submitted'
    ORDER BY s.seq DESC
    LIMIT 1
);
