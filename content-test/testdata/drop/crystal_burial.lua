require ("global")
require ("quest")
-- Drop-gate fixture: a push spends an elemental crystal (picked by offset
-- from the fire crystal) and gives the story item.
GIVER = 1000367;
SPOT = 1090264;
ITEM = 11000096;
FIRE_CRYSTAL = 1000009;
SEQ_000 = 0;
SEQ_010 = 10;

function onStart(player, quest) quest:StartSequence(SEQ_000); end
function onFinish(player, quest, completed) end
function onStateChange(player, quest, sequence)
	quest:SetENpc(GIVER, QFLAG_TALK);
	if (sequence == SEQ_000) then
		quest:SetENpc(SPOT, QFLAG_PUSH, false, true);
	end
end
function onTalk(player, quest, npc)
	local sequence = quest:getSequence();
	if (sequence == SEQ_ACCEPT) then
		if (callClientFunction(player, "delegateEvent", player, quest, "offer") == 1) then
			player:AcceptQuest(quest);
		end
	elseif (sequence == SEQ_010) then
		player:GetItemPackage(INVENTORY_KEYITEMS):RemoveItem(ITEM, 1);
		player:CompleteQuest(quest);
	end
	player:EndEvent();
end
function onPush(player, quest, npc)
	local crystal = FIRE_CRYSTAL + 2;
	local currency = player:GetItemPackage(INVENTORY_CURRENCY);
	if (quest:GetSequence() == SEQ_000 and currency:HasItem(crystal, 1)) then
		currency:RemoveItem(crystal, 1);
		player:GetItemPackage(INVENTORY_KEYITEMS):AddItem(ITEM, 1, 1);
		quest:StartSequence(SEQ_010);
	end
	player:EndEvent();
end
