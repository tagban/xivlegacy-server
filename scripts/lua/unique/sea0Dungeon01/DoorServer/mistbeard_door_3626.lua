require ("global")

-- Mistbeard Cove door isgrp_003626 (sgrp_bg_d1_door_a1) in layout 111
-- (sea_s0_dun01), south out of the west wing's first room. The client draws the cove's west-wing
-- doors shut, with collision, until a DoorServer binds to them; shut,
-- they wall off its west wing (#552), so each one is bound open.
function init(npc)
	return false, false, 0, 0, 111, 3626, true;
end
