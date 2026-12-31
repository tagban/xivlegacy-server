--[[

ConfirmTradeCommand Script

Handles what happens when you accept/refuse a trade

--]]

require ("global")

function onEventStarted(player, actor, triggerName, groupType, result)
	-- Not built yet (#914): tell the player and stop here.
	do notYetAvailable(player, TRADE_NOT_AVAILABLE); return; end

	--Accept
	if (result == 1) then
		GetWorldManager():AcceptTrade(player);
	--Refuse
	elseif (result == 2) then
		GetWorldManager():RefuseTrade(player);
	end
	player:EndEvent();
	
end