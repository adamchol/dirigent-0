-- Existing owners and players predate the updated session_access trigger.
INSERT INTO dirigent.insert_kinds (subject, kind)
  SELECT DISTINCT subject, 'question_answered' FROM dirigent.session_access WHERE role IN ('owner', 'player')
  UNION
  SELECT DISTINCT subject, 'input_requested' FROM dirigent.session_access WHERE role = 'player'
  ON CONFLICT DO NOTHING;
