-- server_guildleve_survive: Survive leves' hold phase, 9 rows. Reloaded whole when this file changes.
-- holdSeconds: how long the area is held before the final targets appear.
-- holdSecondsRecorded: 1 when a 1.0 account gives the time, 0 for the 5-minute default.
-- The monsters that attack during the hold: server_guildleve_survive_wave.
-- finalMob1/2, finalNum1/2: final targets for a leve whose sheet row names none (0: none).
-- A leve with no final targets in either place ("monster horde" leves) is won when the hold ends.
-- Source for every row: eLeMeN FF14's 1.x regional battlecraft leve pages (xivl-captures study
-- elemen-battlecraft-leve-objectives): "Defense time 05:00" (06:40 for 10927 Sharing the Load),
-- the groups that appear during it, and the group that appears at 00:00. The final groups of
-- 10907 (gigantoad), 10927 (anemones), 12508 (flytrap and plasmoid) and 12528 (efts) are the
-- leve sheet's own targets. 10908's bombs and fachans attack during the hold; there is no
-- final group, so it is a horde leve like 10906, 10928, 12507 and 12527.
SET SESSION sql_mode = 'ANSI_QUOTES,PIPES_AS_CONCAT,STRICT_ALL_TABLES,NO_AUTO_VALUE_ON_ZERO,NO_ENGINE_SUBSTITUTION';
DELETE FROM `server_guildleve_survive`;
INSERT INTO `server_guildleve_survive` (`guildleveId`, `holdSeconds`, `holdSecondsRecorded`, `finalMob1`, `finalNum1`, `finalMob2`, `finalNum2`) VALUES
(10906, 300, 1, 0, 0, 0, 0),
(10907, 300, 1, 0, 0, 0, 0),
(10908, 300, 1, 0, 0, 0, 0),
(10927, 400, 1, 0, 0, 0, 0),
(10928, 300, 1, 0, 0, 0, 0),
(12507, 300, 1, 0, 0, 0, 0),
(12508, 300, 1, 0, 0, 0, 0),
(12527, 300, 1, 0, 0, 0, 0),
(12528, 300, 1, 0, 0, 0, 0);
