require ("global")

-- Mistbeard Cove door isgrp_003616 (sgrp_bg_d1_door_f1) in layout 111
-- (sea_s0_dun01), the far west cave of the sea hares. The client draws the cove's west-wing
-- doors shut, with collision, until a DoorServer binds to them; shut,
-- they wall off its west wing (#552), so each one is bound open.
function init(npc)
	return false, false, 0, 0, 111, 3616, true;
end
