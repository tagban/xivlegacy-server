-- Wanted listings (#914 stage 2, the client's bazaar kind 20): a player asks
-- for an item and offers gil or an item for it. One row per listing.
--
-- The wanted item is never a real row: the client is sent it as a wire-only
-- row in bag 7 (so is a gil reward), built from this table at send time;
-- neither has a row in characters_inventory or server_items.
--
-- rewardGil: gil taken from the asker when they listed (held here until the
-- listing is filled or taken down; 0 for an item reward).
-- rewardServerItemId: an item reward, a real row in the asker's bag 7 with a
-- server_items_dealing row of kind 20 (NULL for a gil reward).
-- quality is matched exactly when the listing is filled. createdAt is unix
-- seconds.
CREATE TABLE IF NOT EXISTS characters_bazaar_wanted (
    id                 BIGINT NOT NULL AUTO_INCREMENT PRIMARY KEY,
    characterId        BIGINT NOT NULL,
    itemId             BIGINT NOT NULL,
    quality            TINYINT NOT NULL,
    quantity           INT NOT NULL,
    rewardGil          BIGINT NOT NULL DEFAULT 0,
    rewardServerItemId BIGINT NULL,
    createdAt          BIGINT NOT NULL,
    KEY characters_bazaar_wanted_character (characterId, id),
    UNIQUE KEY characters_bazaar_wanted_reward (rewardServerItemId)
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;
