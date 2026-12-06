-- SMTP envelope recipients (RCPT TO) the receiver reported for this message,
-- lowercased. NULL means unknown (mail ingested before the worker forwarded
-- the envelope): delivery then falls back to the To/Cc/Bcc headers. The same
-- bytes reaching one receiver for several recipients share a row, so ingest
-- unions into this set.
ALTER TABLE raw_inbound_mails ADD COLUMN envelope_recipients TEXT[];
