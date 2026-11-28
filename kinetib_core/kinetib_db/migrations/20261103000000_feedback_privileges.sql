
-- Restrict feedback submissions to the trusted FinTally backend.

-- The feedback feature uses authenticated IPC, not direct Supabase Data API access.

-- The backend connects using its trusted database connection.

--

-- RLS remains enabled. No direct API-role access is required.



REVOKE ALL PRIVILEGES

ON TABLE public.feedback_submissions

FROM PUBLIC, anon, authenticated, service_role;



-- Also restrict direct access to the identity sequence.

DO $revoke_sequence$

DECLARE

    feedback_sequence text;

BEGIN

    feedback_sequence :=

        pg_get_serial_sequence('public.feedback_submissions', 'id');



    IF feedback_sequence IS NULL THEN

        RAISE EXCEPTION

            'feedback_submissions identity sequence was not found';

    END IF;



    EXECUTE format(

        'REVOKE ALL PRIVILEGES ON SEQUENCE %s FROM PUBLIC, anon, authenticated, service_role',

        feedback_sequence::regclass

    );

END

$revoke_sequence$;

