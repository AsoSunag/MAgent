-- Week 7, day 1: worker labels (design decision 18). The projection's
-- copy of each worker's labels, a JSON object of key to value, folded from
-- worker_registered and worker_labels_changed. Every worker before this
-- migration has none, which is what replay folds for it too.
ALTER TABLE workers ADD COLUMN labels TEXT NOT NULL DEFAULT '{}';
