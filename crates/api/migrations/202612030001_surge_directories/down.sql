-- Personal/team units and membership were intentionally deleted at cutover.
-- Reconstructing them would invent ownership; use the cutover backup instead.
DO $$ BEGIN
    RAISE EXCEPTION 'Watershed cannot be reverted; restore the pre-cutover database dump and previous images';
END $$;
