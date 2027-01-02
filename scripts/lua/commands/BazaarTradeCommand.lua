--[[

BazaarTradeCommand Script

Buys from another player's bazaar (#914), or fills their wanted listing.

Args, as the client sends them:
rewardItem: the listing's item reference {actorId = seller, itemPackage = 7, slot}.
seekItemOrCost: the price the buyer was shown (unit price for kind 12).
bazaarActorId: the seller's actor id.
rewardAmount: how many the buyer picked.
rewardItemId: the catalog id.
type9ItemIds: {item1 = server item id}.

Filling a wanted listing (stage 2): seekItemOrCost is the reference of the
item given, from the bag; seekAmount the count the window showed;
rewardItem the listing's reward row; type9ItemIds.item1 its server item id.
A buy is checked against the kind and price this buyer was shown. A fill
names the wanted listing this filler was last sent at that row, and under
lock the server refuses it if that listing is gone or was listed again
(runtime/bazaar_apply.rs fill_request, bazaar_wanted.rs plan_fill).

--]]

require ("global")

function onEventStarted(player, actor, triggerName, rewardItem, seekItemOrCost, seekAmount, arg1, bazaarActorId, rewardAmount, rewardItemId, nameIndex, arg2, type9ItemIds)
	if (BazaarEnabled() and type(seekItemOrCost) == "table") then
		local sid = nil;
		local slot = nil;
		local asker = bazaarActorId;
		if (type(type9ItemIds) == "table") then
			sid = type9ItemIds.item1;
		end
		if (type(rewardItem) == "table") then
			slot = rewardItem.slot;
			if (asker == nil) then
				asker = rewardItem.actorId;
			end
		end
		player:BazaarFill(asker, sid, slot, seekItemOrCost.itemPackage, seekItemOrCost.slot, seekAmount);
		player:EndEvent();
		return;
	end
	if (not BazaarEnabled() or type(seekItemOrCost) ~= "number") then
		notYetAvailable(player, BAZAAR_NOT_AVAILABLE);
		return;
	end
	local serverItemId = nil;
	local slot = nil;
	if (type(type9ItemIds) == "table") then
		serverItemId = type9ItemIds.item1;
	end
	if (type(rewardItem) == "table") then
		slot = rewardItem.slot;
	end
	player:BazaarBuy(bazaarActorId, serverItemId, slot, seekItemOrCost, rewardAmount);
	player:EndEvent();
end
