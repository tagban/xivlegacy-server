--[[

TradeOfferCommand Script

Handles what happens when you invite to trade

--]]

require ("global")

function onEventStarted(player, actor, triggerName, name, arg1, arg2, arg3, actorId)	
	-- Not built yet (#914): tell the player and stop here.
	do notYetAvailable(player, TRADE_NOT_AVAILABLE); return; end

	local otherActor = nil;

	--ActorID Search
	if (actorId ~= nil) then
		otherActor = player:GetZone():FindActorInArea(actorId);
	--Name Search
	elseif (name ~= nil) then
		otherActor = player:GetZone():FindPCInZone(name);
	end
	
	if (otherActor ~= nil) then
		GetWorldManager():CreateTradeGroup(player, otherActor);
	else
	end
	
	player:EndEvent();	
end