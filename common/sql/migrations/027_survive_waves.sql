-- Survive leves' hold waves (#821): the monsters that attack during a hold
-- come in groups, in turn, as the 1.0 guides give them ("a group of 1-2
-- jackals and a group of 4 rams appear several times"), instead of one
-- monster kept 3 up. holdMob and holdUp give way to these rows.
CREATE TABLE IF NOT EXISTS `server_guildleve_survive_wave` (
    `guildleveId` INT UNSIGNED NOT NULL,
    `wave` TINYINT UNSIGNED NOT NULL,
    `mob` INT UNSIGNED NOT NULL,
    `minUp` TINYINT UNSIGNED NOT NULL,
    `maxUp` TINYINT UNSIGNED NOT NULL,
    PRIMARY KEY (`guildleveId`, `wave`)
);
ALTER TABLE server_guildleve_survive
    DROP COLUMN holdMob,
    DROP COLUMN holdUp;
