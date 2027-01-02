--[[

RequestInformationCommand Script

The journal's requests: "activegl" (a held regional leve's page, #479)
and "glHist" (the Leve History window's newest eight wins, #1026) are
answered by the map server itself. Anything else just ends the event.

--]]

function onEventStarted(player, actor, request)
	player:EndEvent();
end
