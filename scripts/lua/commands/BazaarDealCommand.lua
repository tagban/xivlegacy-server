--[[

BazaarDealCommand Script

Puts an item from the bag into the player's bazaar (#914), or changes a
listing's kind and price.

Every bazaar listing has a reward (what the buyer gets) and a seek (what the
seller wants: gil or an item). Items for gil use the client's kinds 11 (one
item), 12 (sold one by one at a unit price) and 13 (sold as a set at a total
price). Kind 20 is a wanted listing (stage 2): the player asks for an item
and offers gil or an item for it. Kinds 30 and 40 get the "not yet" line and
nothing moves.

Args, as the client sends them:
rewardItem: the item reference {itemPackage, slot, ...}.
seekItem: 1000001 (gil) for a gil listing.
bazaarMode: the kind (11, 12, 13; 20/30/40 seek).
bazaarActor: the seller's actor id.
rewardAmount: how many of the stack go up.
seekAmount: the unit price (12) or the listing's price (11, 13).
type9ItemIds: {item1 = server item id}.

For kind 20:
rewardItem: 1000001 (gil), or the reward item's reference.
seekItem: the reference of the item sought, in the player's own bag (it
  stays there: it only names the item and quality).
rewardAmount: the gil offered, or how many of the reward's stack.
seekAmount: how many are sought.
type9ItemIds: {item1 = the reward's server item id (the sought item's for
  gil), item2 = the sought item's}.

The server checks everything again under lock (runtime/bazaar_apply.rs).

--]]

require ("global")

GIL_ITEM_ID = 1000001;

function onEventStarted(player, actor, triggerName, rewardItem, seekItem, bazaarMode, arg1, bazaarActor, rewardAmount, seekAmount, arg2, arg3, type9ItemIds)
	local mode = tonumber(bazaarMode);
	if (BazaarEnabled() and mode == 20 and type(seekItem) == "table") then
		local ids = {};
		if (type(type9ItemIds) == "table") then
			ids = type9ItemIds;
		end
		if (rewardItem == GIL_ITEM_ID) then
			player:BazaarSeek(mode, ids.item1, seekItem.itemPackage, seekItem.slot, seekAmount,
				nil, nil, nil, nil, rewardAmount);
		elseif (type(rewardItem) == "table") then
			player:BazaarSeek(mode, ids.item2, seekItem.itemPackage, seekItem.slot, seekAmount,
				ids.item1, rewardItem.itemPackage, rewardItem.slot, rewardAmount, nil);
		else
			-- Neither gil nor an item: the server refuses it.
			player:BazaarSeek(mode, nil, nil, nil, nil, nil, nil, nil, nil, nil);
		end
		player:EndEvent();
		return;
	end
	if (not BazaarEnabled() or type(rewardItem) ~= "table" or seekItem ~= GIL_ITEM_ID
		or (mode ~= 11 and mode ~= 12 and mode ~= 13)) then
		notYetAvailable(player, BAZAAR_NOT_AVAILABLE);
		return;
	end
	local serverItemId = nil;
	if (type(type9ItemIds) == "table") then
		serverItemId = type9ItemIds.item1;
	end
	player:BazaarDeal(serverItemId, rewardItem.itemPackage, rewardItem.slot, mode, rewardAmount, seekAmount);
	player:EndEvent();
end
