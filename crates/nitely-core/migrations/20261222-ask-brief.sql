-- What a short decision carries besides its question and options (NIT-803, crates/nitely-core/src/ask_brief.rs),
-- as JSON: its kind, what is at stake, why it needs the person, each option's consequence, the
-- recommendation and the evidence. NULL for a question asked in words only, as every one before this.
ALTER TABLE ask ADD COLUMN brief TEXT;
