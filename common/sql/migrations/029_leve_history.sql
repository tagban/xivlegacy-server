-- Leve history (#1026): every leve a character has won, one row per player
-- paid for it. The Journal's Leve History window (system command 24212,
-- "glHist") shows the newest eight; the rest stay for the reports. leveId is
-- a regional leve's id (up to 120000) or a local leve's quest id (above).
-- completedAt is unix seconds. Wins from before this migration were never
-- recorded and can't be recovered.
CREATE TABLE IF NOT EXISTS characters_leve_history (
    id          BIGINT NOT NULL AUTO_INCREMENT PRIMARY KEY,
    characterId BIGINT NOT NULL,
    leveId      BIGINT NOT NULL,
    completedAt BIGINT NOT NULL,
    KEY characters_leve_history_character (characterId, completedAt)
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;
