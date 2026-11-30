require ("global")

-- Nanawa Mines door isgrp_002720 (sgrp_bg_d2_door_a1) in layout 412
-- (wil_w0_dun02). The gate west of the aetheryte (#544). The client draws Nanawa's doors shut, with
-- collision, until a DoorServer binds to them; 1.0's mine was open
-- throughout, so each one is bound open.
function init(npc)
	return false, false, 0, 0, 412, 2720, true;
end
