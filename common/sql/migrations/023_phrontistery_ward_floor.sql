-- Phrontistery sickroom ward (#513): the Man0u1 ward cast (2425-2430) and the
-- Man2u0 sickroom cast (27658-27660) stood behind the ward door in zone 209,
-- where the client map has no room and no floor: players warped there stood
-- in a black void. They now stand on the sunken floor at the east end of the
-- hall (y 228.2, checked against the client's collision with tools/nav).
UPDATE `server_spawn_locations` SET `positionX` = -203.0, `positionY` = 228.2, `positionZ` = 304.0, `rotation` = -2.0 WHERE `id` = 2425;
UPDATE `server_spawn_locations` SET `positionX` = -201.0, `positionY` = 228.2, `positionZ` = 303.0, `rotation` = -2.2 WHERE `id` = 2426;
UPDATE `server_spawn_locations` SET `positionX` = -200.0, `positionY` = 228.2, `positionZ` = 301.5, `rotation` = -1.9 WHERE `id` = 2427;
UPDATE `server_spawn_locations` SET `positionX` = -201.0, `positionY` = 228.2, `positionZ` = 299.0, `rotation` = -1.4 WHERE `id` = 2428;
UPDATE `server_spawn_locations` SET `positionX` = -199.0, `positionY` = 228.2, `positionZ` = 300.0, `rotation` = -1.6 WHERE `id` = 2429;
UPDATE `server_spawn_locations` SET `positionX` = -205.0, `positionY` = 228.2, `positionZ` = 297.0, `rotation` = -1.0 WHERE `id` = 2430;
UPDATE `server_spawn_locations` SET `positionX` = -203.0, `positionY` = 228.2, `positionZ` = 295.0, `rotation` = -1.2 WHERE `id` = 27658;
UPDATE `server_spawn_locations` SET `positionX` = -201.0, `positionY` = 228.2, `positionZ` = 294.0, `rotation` = -1.4 WHERE `id` = 27659;
UPDATE `server_spawn_locations` SET `positionX` = -206.0, `positionY` = 228.2, `positionZ` = 294.0, `rotation` = -0.6 WHERE `id` = 27660;
