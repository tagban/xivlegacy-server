--[[

TradeExecuteCommand Script

Handles all trading between players

Functions:

processTradeCommandOpenTray() - Opens the trade widget.
processTradeCommandCloseTray() - Closes the trade widget.
processTradeCommandReply(command, params) - Operates the trade widget.
processUpdateTradeCommandTrayData() - ?

Commands:

set: TradeWidget resets "Set Mode" (turned on once item selected while waiting for reply).
back: TradeWidget resets "Choose Mode" (turned on when ui operation is done).
fix: You have accepted the deal.
targetfix: Target has accepted the deal.
doedit: You have canceled your accept.
reedit: Target has canceled their accept.

--]]

require ("global")

-- Stage 1 (#914): open the window and log what each poll returns.
function onEventStarted(player, actor, triggerName)
	local exec = GetStaticActor("TradeExecuteCommand");
	callClientFunction(player, "delegateCommand", exec, "processTradeCommandOpenTray");
	callClientFunction(player, "delegateCommand", exec, "processTradeCommandReply", "back");
	while (true) do
		local view = player:GetTradeView();
		if (view ~= nil) then
			player:TradePollSent(view.revision);
		end
		local open, op, tradeSlot, itemRef, quantity, pkg, slot = callClientFunction(player, "delegateCommand", exec, "processUpdateTradeCommandTrayData");
		player:TradeLogPoll(open, op, tradeSlot, itemRef, quantity, pkg, slot);
		view = player:GetTradeView();
		if (view == nil) then
			break;
		end
		if (open == false or open == nil) then
			GetWorldManager():CancelTrade(player);
			break;
		end
		-- The partner's OK state, every poll (as Meteor).
		if (view.partnerAccepted) then
			callClientFunction(player, "delegateCommand", exec, "processTradeCommandReply", "targetfix");
		else
			callClientFunction(player, "delegateCommand", exec, "processTradeCommandReply", "reedit");
		end
		if (op == 3 or op == 4) then
			-- The client counts packages and slots from 1.
			player:TradeOffer(tradeSlot - 1, pkg - 1, slot - 1, quantity);
			callClientFunction(player, "delegateCommand", exec, "processTradeCommandReply", "set");
		elseif (op == 1) then
			player:TradeClear(tradeSlot - 1);
			callClientFunction(player, "delegateCommand", exec, "processTradeCommandReply", "set");
		elseif (op == 2) then
			player:TradeClear(nil);
			callClientFunction(player, "delegateCommand", exec, "processTradeCommandReply", "set");
		elseif (op == 11) then
			GetWorldManager():CancelTrade(player);
			break;
		elseif (op == 12) then
			player:TradeOk();
			callClientFunction(player, "delegateCommand", exec, "processTradeCommandReply", "fix");
		elseif (op == 13) then
			player:TradeReEdit();
			callClientFunction(player, "delegateCommand", exec, "processTradeCommandReply", "doedit");
		end
	end
	callClientFunction(player, "delegateCommand", exec, "processTradeCommandCloseTray");
	player:EndEvent();
end
