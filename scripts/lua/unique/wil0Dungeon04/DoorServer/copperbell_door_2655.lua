require ("global")

-- Copperbell Mines door isgrp_002655 (sgrp_bg_d4_door_a1) in layout 414
-- (wil_w0_dun04). It stood across the way to Etc1u2's dapper cadavers (#550). The client draws the mine's doors shut, with
-- collision, until a DoorServer binds to them; the open-world mine was
-- open throughout, so each one is bound open.
function init(npc)
	return false, false, 0, 0, 414, 2655, true;
end
