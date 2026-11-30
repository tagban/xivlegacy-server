require ("global")

-- Copperbell Mines door isgrp_002645 (sgrp_bg_d4_door_b1) in layout 414
-- (wil_w0_dun04). The client draws the mine's doors shut, with
-- collision, until a DoorServer binds to them; the open-world mine was
-- open throughout, so each one is bound open.
function init(npc)
	return false, false, 0, 0, 414, 2645, true;
end
