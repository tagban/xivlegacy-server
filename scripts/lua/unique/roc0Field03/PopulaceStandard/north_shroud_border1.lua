require ("global")

-- Region border: the road at the south end of the Coerthas Eastern Lowlands
-- goes on into the North Shroud, a separate region (no seam), so walking into
-- this circle loads the North Shroud. The player lands on the upper road east
-- of its west edge, facing away from the circle that leads back (#564).
function onEventStarted(player, npc)
	player:EndEvent();
	-- A push the client sends while still loading can name the zone it just left.
	if (player:GetZoneID() ~= 145) then
		return;
	end
	GetWorldManager():DoZoneChange(player, 152, nil, 0, 15, -1600.00, 31.90, -1765.00, 1.089);
end
