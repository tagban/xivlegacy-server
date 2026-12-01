require ("global")

-- Region border: the upper road at the North Shroud's west edge goes on into
-- Coerthas, a separate region (no seam), so walking into this circle loads
-- the Coerthas Eastern Lowlands. The player lands on the road south of Owl's
-- Nest, facing north and clear of the circle that leads back, so they don't
-- bounce (#564).
function onEventStarted(player, npc)
	player:EndEvent();
	-- A push the client sends while still loading can name the zone it just left.
	if (player:GetZoneID() ~= 152) then
		return;
	end
	GetWorldManager():DoZoneChange(player, 145, nil, 0, 15, 1852.00, 141.50, 1790.00, -3.086);
end
