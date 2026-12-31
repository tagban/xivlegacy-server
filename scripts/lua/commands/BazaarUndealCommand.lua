--[[

BazaarUndealCommand Script

Takes a listing out of the player's bazaar and back into the bag (#914).
Works while bazaars are switched off, so nothing stays stuck in bag 7.

rewardItem: the listing's item reference {itemPackage = 7, slot, ...}.
type9ItemIds: {item1 = server item id}.

Lines the server uses (client text ids):
25107 - Your bazaar is either full or already contains that unique item.
25111 - Unable to complete transaction.
25112 - You are unable to remove the item from your bazaar. You cannot hold any more items.

--]]

require ("global")

function onEventStarted(player, actor, triggerName, rewardItem, seekItem, bazaarType, narg, bazaarActor, rewardAmount, seekAmount, narg2, narg3, type9ItemIds)
	local serverItemId = nil;
	local slot = nil;
	if (type(type9ItemIds) == "table") then
		serverItemId = type9ItemIds.item1;
	end
	if (type(rewardItem) == "table") then
		slot = rewardItem.slot;
	end
	player:BazaarUndeal(serverItemId, slot);
	player:EndEvent();
end
