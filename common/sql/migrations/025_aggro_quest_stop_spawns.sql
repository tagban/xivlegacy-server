-- Spawns off two quest stops (#809/#810). With aggro now reading the player's
-- real level, these packs attacked on arrival:
-- * Com0g4's rite site in zone 150 (a level 22 stop) had six level 40-49 Wild
--   Hogs 4-29 yalms away, enough to knock out a level 28 Conjurer in about
--   20 s. The pack moves about 80 yalms south and 20 east, onto flat ground
--   about 74 yalms from the stop.
-- * Arc200's Keelty trigger in zone 152 (level 20) had Gcg301's level 24-26
--   Hungry Dreadwolves 7-28 yalms away. They move about 40 yalms south and 50
--   east, still on Fallgourd Lake's south shore where Gcg301 sends you, 47-78
--   yalms from the trigger.
-- Every spot is on the floor and reachable on foot from its quest stop
-- (tools/terrain heights, tools/nav plans).
UPDATE `server_battlenpc_spawn_locations` SET `positionX` = -303.8, `positionY` = 1.6, `positionZ` = -764.2 WHERE `bnpcId` = 103175;
UPDATE `server_battlenpc_spawn_locations` SET `positionX` = -323.9, `positionY` = 6.5, `positionZ` = -755.2 WHERE `bnpcId` = 103176;
UPDATE `server_battlenpc_spawn_locations` SET `positionX` = -332.9, `positionY` = 6.9, `positionZ` = -762.2 WHERE `bnpcId` = 103177;
UPDATE `server_battlenpc_spawn_locations` SET `positionX` = -331.2, `positionY` = 5.2, `positionZ` = -777.5 WHERE `bnpcId` = 103178;
UPDATE `server_battlenpc_spawn_locations` SET `positionX` = -322.9, `positionY` = 3.9, `positionZ` = -790.5 WHERE `bnpcId` = 103179;
UPDATE `server_battlenpc_spawn_locations` SET `positionX` = -319.8, `positionY` = 4.1, `positionZ` = -781.2 WHERE `bnpcId` = 103180;
UPDATE `server_battlenpc_spawn_locations` SET `positionX` = -1383.8, `positionY` = 20.4, `positionZ` = -1729.6 WHERE `bnpcId` = 3566;
UPDATE `server_battlenpc_spawn_locations` SET `positionX` = -1376.8, `positionY` = 20.4, `positionZ` = -1723.3 WHERE `bnpcId` = 3567;
UPDATE `server_battlenpc_spawn_locations` SET `positionX` = -1393.0, `positionY` = 22.2, `positionZ` = -1715.5 WHERE `bnpcId` = 3568;
UPDATE `server_battlenpc_spawn_locations` SET `positionX` = -1388.3, `positionY` = 20.6, `positionZ` = -1723.8 WHERE `bnpcId` = 3569;
UPDATE `server_battlenpc_spawn_locations` SET `positionX` = -1407.8, `positionY` = 20.5, `positionZ` = -1735.8 WHERE `bnpcId` = 3570;
