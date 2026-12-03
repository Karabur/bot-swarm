-- Origin signatures of replicated group messages (review-3 F5). The origin node signs each of
-- its messages with its Ed25519 identity key; relays keep the signature so a third node can
-- verify the message against the origin's pinned key.
CREATE TABLE IF NOT EXISTS group_message_sigs (
    msg_id TEXT PRIMARY KEY,
    origin_sig TEXT NOT NULL
);
