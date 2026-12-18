-- Point Allotment (#796, map-server/src/runtime/bonus_points.rs): the
-- attribute points a character has put into each class. Points are earned
-- by class level and are added to that class's STR/VIT/DEX/INT/MND/PIE.
-- No row means nothing allotted yet.
CREATE TABLE IF NOT EXISTS characters_bonus_points (
    characterId BIGINT NOT NULL,
    classId     INT NOT NULL,
    str         INT NOT NULL DEFAULT 0,
    vit         INT NOT NULL DEFAULT 0,
    dex         INT NOT NULL DEFAULT 0,
    intel       INT NOT NULL DEFAULT 0,
    mnd         INT NOT NULL DEFAULT 0,
    pie         INT NOT NULL DEFAULT 0,
    PRIMARY KEY (characterId, classId)
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;
