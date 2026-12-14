-- A direct chat the user finished: the sidebar lists it in the Bot's "Completed" group, and
-- the chat pane offers Resume instead of the message box. NULL: the chat is active.
ALTER TABLE sessions ADD COLUMN finished_at_ms INTEGER;
