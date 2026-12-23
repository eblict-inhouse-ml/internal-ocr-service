-- Handwritten flag per job (change add-handwritten-flag, design D4). Set once
-- from the submission's optional `isHandWritten` part and sent upstream as
-- `isHandWritten=true` on the SSE status call. Existing rows read as false.
-- Table-level grants on `jobs` already cover the new column.

ALTER TABLE jobs ADD COLUMN handwritten boolean NOT NULL DEFAULT false;
