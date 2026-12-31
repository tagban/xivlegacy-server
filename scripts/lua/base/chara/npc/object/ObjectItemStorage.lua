--[[

ObjectItemStorage Script

Functions:

storageMenu() - Shows store/retrieve/help menu.
selectCategory() - Shows the category menu
selectStoreItem(nil, categoryId) - Shows store item menu
selectReceiveItem(nil, categoryId) - Shows retrieve item menu

Storing and taking out aren't built yet (#932): storing deleted the item
with no record, and taking out gave whatever id the client sent. Both
choices now say so and change nothing. No spawn uses this class today.
--]]

require ("global")

function init(npc)
	return false, false, 0, 0;
end

function onEventStarted(player, npc, triggerName)
	local storageChoice = callClientFunction(player, "storageMenu");
	if (storageChoice == 1 or storageChoice == 2) then
		player:SendMessage(MESSAGE_TYPE_SYSTEM, "", "Item storage isn't available yet. Nothing was stored or taken out.");
	end
	player:EndEvent();
end
