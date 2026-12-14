-- openmig:generated

-- Replace function "dirigent"."grant_insert_kinds"()
CREATE OR REPLACE FUNCTION "dirigent"."grant_insert_kinds"() RETURNS trigger LANGUAGE plpgsql VOLATILE CALLED ON NULL INPUT SECURITY DEFINER PARALLEL UNSAFE COST 100 SET search_path TO 'dirigent', 'pg_catalog' AS $$DECLARE
  who text;
  wanted text[];
  inputs text[] := ARRAY['user_message', 'user_interrupt', 'titled', 'secret_answered', 'question_answered',
    'queued_message', 'queue_change'];
  every_kind text[] := inputs || ARRAY['queue_applied',
    'player_attached', 'player_detached', 'player_failed', 'workspace_ready',
    'workspace_restored', 'checkpoint', 'checkpoint_failed', 'turn_started', 'steered',
    'model_delta', 'assistant_message', 'model_cancelled', 'error', 'compaction_started', 'compacted',
    'compaction_failed', 'tool_result', 'turn_ended', 'session_update', 'files_changed',
    'secrets_changed', 'imported', 'model_changed', 'memory_changed', 'input_requested'];
  conversation text[] := ARRAY[
    'user_message', 'turn_started', 'steered', 'assistant_message', 'tool_result',
    'turn_ended', 'compacted', 'titled', 'files_changed', 'imported'];
BEGIN
  FOREACH who IN ARRAY ARRAY[OLD.subject, NEW.subject] LOOP
    CONTINUE WHEN who IS NULL;
    wanted := CASE
      WHEN EXISTS (SELECT FROM session_access WHERE subject = who AND role = 'player')
        THEN every_kind
      WHEN EXISTS (SELECT FROM session_access WHERE subject = who AND role = 'importer')
        THEN conversation
      WHEN EXISTS (SELECT FROM session_access WHERE subject = who AND role = 'owner')
        THEN inputs
      ELSE ARRAY[]::text[]
    END;
    -- as it should be, whatever another transaction did meanwhile
    INSERT INTO insert_kinds (subject, kind) SELECT who, unnest(wanted)
      ON CONFLICT DO NOTHING;
    DELETE FROM insert_kinds WHERE subject = who AND kind <> ALL (wanted);
  END LOOP;
  RETURN NULL;
END
$$;
