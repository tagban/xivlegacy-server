require ("global")

-- Mistbeard Cove door isgrp_003621 (sgrp_bg_d1_door_d1) in layout 111
-- (sea_s0_dun01), on the way south to the jackals and elementals. The client draws the cove's west-wing
-- doors shut, with collision, until a DoorServer binds to them; shut,
-- they wall off its west wing (#552), so each one is bound open.
function init(npc)
	return false, false, 0, 0, 111, 3621, true;
end
