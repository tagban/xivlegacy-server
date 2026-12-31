--[[

TradeOfferCommand Script

Handles what happens a player cancels a trade

--]]

require ("global")

function onEventStarted(player, actor, triggerName, commandId, result)	
	GetWorldManager():CancelTrade(player);
	player:EndEvent();
	
end