--[[

TradeOfferCommand Script

Handles what happens a player cancels a trade

--]]

require ("global")

function onEventStarted(player, actor, triggerName, commandId, result)	
	-- Not built yet (#914): tell the player and stop here.
	do notYetAvailable(player, TRADE_NOT_AVAILABLE); return; end

	GetWorldManager():CancelTrade(player);
	player:EndEvent();
	
end