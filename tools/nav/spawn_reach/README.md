# spawn_reach: open-world spawns nobody can walk to (#658)

1. `audit.py REPO flagged.csv`: open-world rows of `server_battlenpc_spawn_locations` standing more than 8
   yalms above the lowest client floor at their x/z. That's only a flag: the lowest floor is often a cave or
   the sea bed under a spawn on the ground.
2. `reach.py REPO flagged.csv out.csv [--zones Z,Z] [--tag] [--start ZONE:X,Y,Z]`: for each flagged row, `nav.World.plan` from the
   zone's nearest aetheryte to the row's own height.
   - **keep**: the walk reaches it (a plateau with a way up).
   - **move**: the first lower floor under it, top down, that a walk reaches.
   - **shift**: nothing under it is reachable; the nearest reachable floor within 40 yalms.
   - **manual**: none of those.

   The run resumes where `out.csv` left off. `--tag` keeps only rows whose `tag` column is set (the quest
   targets were tagged by hand for the first batch). Zones not in `zones.json` are skipped. A zone with no aetheryte (a dungeon) needs `--start ZONE:X,Y,Z`, its entrance.
3. `apply.py REPO flagged.csv out.csv...`: writes move/shift rows into the SQL file. A manual row goes 1.5
   yalms beside the nearest reachable row of its group.

Needs the 1.23b client (`XIV_CLIENT`, as for tools/nav). Rows a quest script places for its own scene
(such as the `man2u0_*` rows in zone 175) should be left out of `out.csv` by hand.

Dungeons: the planner does not open dungeon doors, so in Dzemael (231) most walks from the entrance
stop at a closed chamber. There the sweep only moved rows that float above every floor of the
layout (`dy` over 1.5 to the nearest floor); a row standing on any floor stays, whatever the walk says.
