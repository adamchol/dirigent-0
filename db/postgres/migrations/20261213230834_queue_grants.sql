-- Existing sessions need the same permissions as newly granted ones.
INSERT INTO dirigent.insert_kinds (subject, kind)
  SELECT DISTINCT subject, unnest(ARRAY['queued_message', 'queue_change'])
  FROM dirigent.session_access WHERE role IN ('owner', 'player')
  ON CONFLICT DO NOTHING;
INSERT INTO dirigent.insert_kinds (subject, kind)
  SELECT DISTINCT subject, 'queue_applied' FROM dirigent.session_access WHERE role = 'player'
  ON CONFLICT DO NOTHING;
