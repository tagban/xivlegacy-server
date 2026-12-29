-- server_guildleve_survive_wave: the groups that attack during a Survive leve's hold, 11 rows.
-- Reloaded whole when this file changes. The groups come in turn (wave 1, 2, 1, 2 ...).
-- mob: display-name id; minUp/maxUp: the group's size as the source gives it.
-- Source: eLeMeN FF14's 1.x regional battlecraft leve pages (xivl-captures study
-- elemen-battlecraft-leve-objectives). It names the family ("jackal", "ram"); the kind is ours:
-- a level 40-49 member of that family from the Gamer Escape mob pages (xivl-captures
-- gamerescape-tables), in the leve's region where there is one.
--   10906 Keeping the Peace: jackals 1-2 and rams 4 (Wild Jackal, Stray Karakul Ram).
--   10907 Dropping Like Flies: slugs 2-3 (Ghost Slug).
--   10908 On the Beating Path: bombs 1-2 and fachans 3 (Smoke Bomb, Fachan).
--   10927 Sharing the Load: water elementals 1-3 (Water Elemental).
--   10928 Cliff Haranguers: bog yarzons 1-3 (Bog Yarzon).
--   12507 Fire Fighting: pterocs 1-3 (Ill-tempered Pteroc).
--   12508 All Nine Ivies is a Stage: gnats 1-2 (Bile Gnat).
--   12527 All Treespeak is a Stage: fachans 1-3 (Fachan).
--   12528 Sweet Revenge: pterocs 1-2 (Ill-tempered Pteroc).
SET SESSION sql_mode = 'ANSI_QUOTES,PIPES_AS_CONCAT,STRICT_ALL_TABLES,NO_AUTO_VALUE_ON_ZERO,NO_ENGINE_SUBSTITUTION';
DELETE FROM `server_guildleve_survive_wave`;
INSERT INTO `server_guildleve_survive_wave` (`guildleveId`, `wave`, `mob`, `minUp`, `maxUp`) VALUES
(10906, 1, 3101405, 1, 2),
(10906, 2, 3206010, 4, 4),
(10907, 1, 3104204, 2, 3),
(10908, 1, 3101603, 1, 2),
(10908, 2, 3201701, 3, 3),
(10927, 1, 3105101, 1, 3),
(10928, 1, 3205507, 1, 3),
(12507, 1, 3200107, 1, 3),
(12508, 1, 3200602, 1, 2),
(12527, 1, 3201701, 1, 3),
(12528, 1, 3200107, 1, 2);
