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

-- The trade window (#914). The server keeps the trade (offers, OKs, the
-- swap); this loop polls the window about once a second, passes on what
-- the player did, and keeps the window's OK marks in step with the
-- server's.
function onEventStarted(player, actor, triggerName)
	local exec = GetStaticActor("TradeExecuteCommand");
	local function reply(what)
		callClientFunction(player, "delegateCommand", exec, "processTradeCommandReply", what);
	end
	callClientFunction(player, "delegateCommand", exec, "processTradeCommandOpenTray");
	reply("back");
	-- Revisions the last two polls were sent at, newest first.
	local polledAt, polledBefore = nil, nil;
	-- What the window shows for this player's own OK.
	local shownAccepted = false;
	while (true) do
		local view = player:GetTradeView();
		if (view == nil) then
			break;
		end
		polledBefore = polledAt;
		polledAt = view.revision;
		player:TradePollSent(view.revision);
		local open, op, tradeSlot, itemRef, quantity = callClientFunction(player, "delegateCommand", exec, "processUpdateTradeCommandTrayData");
		view = player:GetTradeView();
		if (view == nil) then
			-- Ended (swapped, cancelled, or the two can't trade any more).
			break;
		end
		if (open == false or open == nil) then
			GetWorldManager():CancelTrade(player);
			break;
		end
		-- The partner's OK, every poll.
		if (view.partnerAccepted) then
			reply("targetfix");
		else
			reply("reedit");
		end
		-- Any change clears both OKs: the window goes back to editing.
		if (shownAccepted and not view.iAccepted) then
			reply("doedit");
			shownAccepted = false;
		end
		if (op == 3 or op == 4) then
			-- itemRef is the window's item table, in server numbering.
			player:TradeOffer(tradeSlot - 1, itemRef, quantity);
			reply("set");
		elseif (op == 1) then
			player:TradeClear(tradeSlot - 1);
			reply("set");
		elseif (op == 2) then
			player:TradeClear(nil);
			reply("set");
		elseif (op == 11) then
			GetWorldManager():CancelTrade(player);
			break;
		elseif (op == 12) then
			-- The OK counts only if this poll and the one before went out
			-- at the trade's current revision (the server checks too).
			local current = polledAt == view.revision and polledBefore == view.revision;
			player:TradeOk(current);
			if (current) then
				reply("fix");
				shownAccepted = true;
			else
				reply("doedit");
			end
		elseif (op == 13) then
			player:TradeReEdit();
			reply("doedit");
			shownAccepted = false;
		end
	end
	callClientFunction(player, "delegateCommand", exec, "processTradeCommandCloseTray");
	player:EndEvent();
end
