--[[

TradeOfferCommand Script

Handles what happens when you invite to trade

--]]

require ("global")

function onEventStarted(player, actor, triggerName, name, arg1, arg2, arg3, actorId)
	-- From the target menu the client sends the actor id; typed, a name.
	if (actorId ~= nil) then
		GetWorldManager():CreateTradeGroup(player, actorId);
	elseif (name ~= nil) then
		GetWorldManager():CreateTradeGroup(player, name);
	end
	player:EndEvent();
end
