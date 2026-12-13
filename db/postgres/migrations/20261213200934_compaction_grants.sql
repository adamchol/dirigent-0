-- Players already holding a session predate the updated session_access trigger.
INSERT INTO dirigent.insert_kinds (subject, kind)
  SELECT DISTINCT subject, 'compaction_started' FROM dirigent.session_access WHERE role = 'player'
  ON CONFLICT DO NOTHING;
