--[[

BazaarDealCommand Script

Puts an item from the bag into the player's bazaar (#914), or changes a
listing's kind and price.

Every bazaar listing has a reward (what the buyer gets) and a seek (what the
seller wants: gil or an item). Stage 1 sells for gil only, with the
client's kinds 11 (one item), 12 (sold one by one at a unit price) and 13
(sold as a set at a total price). Seek listings (kinds 20, 30, 40) get the
"not yet" line and nothing moves.

Args, as the client sends them:
rewardItem: the item reference {itemPackage, slot, ...}.
seekItem: 1000001 (gil) for a gil listing.
bazaarMode: the kind (11, 12, 13; 20/30/40 seek).
bazaarActor: the seller's actor id.
rewardAmount: how many of the stack go up.
seekAmount: the unit price (12) or the listing's price (11, 13).
type9ItemIds: {item1 = server item id}.

The server checks everything again under lock (runtime/bazaar_apply.rs).

--]]

require ("global")

GIL_ITEM_ID = 1000001;

function onEventStarted(player, actor, triggerName, rewardItem, seekItem, bazaarMode, arg1, bazaarActor, rewardAmount, seekAmount, arg2, arg3, type9ItemIds)
	local mode = tonumber(bazaarMode);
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
