--[[

Common Retainer Stuff

Retainer Say Codes:

1: Hired
2: When called
3: Error when cannot call retainer
4: Dismissed
5: ??
6: Sold X items report.
7: Nothing got sold.
8: Retainer payed???
9: Retainer dismissed due to not paid.
10: Retainer dismissed by player.


--]]

function doItemTrade(player, retainer)
	callClientFunction(player, "eventTalkRetainerItemTrade", 1);
	
	while (true) do
		resultCode, item, un1, quantity, itemId, quality = callClientFunction(player, "eventTalkRetainerItemTrade", 2);		
		
		-- Retrieve (31) and entrust (32) move nothing yet. The server
		-- doesn't keep a retainer's bag by slot, and entrusting would drop
		-- the item's quality, so a move could lose or change an item. These
		-- used to stop the script at RemoveItemAtSlot, which didn't exist.
		if (resultCode == 31 or resultCode == 32) then
			player:SendMessage(0x20, "", "Retainers can't hold or return items yet.");
		end
		
		callClientFunction(player, "eventReturnResult", resultCode, false);
		
		if (resultCode == 100) then
			break
		end
	end
	
	callClientFunction(player, "eventTalkRetainerItemTrade", 3);
end

function doBazaar(player, retainer)
	callClientFunction(player, "eventTalkRetainerItemList", 1);
	callClientFunction(player, "eventTalkRetainerItemList", 2);	
	callClientFunction(player, "eventTalkRetainerItemList", 3);
end