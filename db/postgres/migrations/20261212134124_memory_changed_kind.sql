-- Existing leases predate the updated session_access trigger.
INSERT INTO dirigent.insert_kinds (subject, kind)
  SELECT DISTINCT subject, 'memory_changed' FROM dirigent.session_access WHERE role = 'player'
  ON CONFLICT DO NOTHING;
