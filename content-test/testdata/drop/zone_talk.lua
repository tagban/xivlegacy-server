require ("global")
require ("quest")
-- Drop-gate fixture: the story item comes from a talk that checks the zone.
GIVER = 1000367;
ITEM = 11000096;
GRIDANIA = 155;
SEQ_000 = 0;
SEQ_010 = 10;

function onStart(player, quest) quest:StartSequence(SEQ_000); end
function onFinish(player, quest, completed) end
function onStateChange(player, quest, sequence)
	quest:SetENpc(GIVER, QFLAG_TALK);
end
function onTalk(player, quest, npc)
	local sequence = quest:getSequence();
	if (sequence == SEQ_ACCEPT) then
		if (callClientFunction(player, "delegateEvent", player, quest, "offer") == 1) then
			player:AcceptQuest(quest);
		end
	elseif (sequence == SEQ_000 and player:GetZoneID() == GRIDANIA) then
		player:GetItemPackage(INVENTORY_KEYITEMS):AddItem(ITEM, 1, 1);
		quest:StartSequence(SEQ_010);
	elseif (sequence == SEQ_010) then
		player:GetItemPackage(INVENTORY_KEYITEMS):RemoveItem(ITEM, 1);
		player:CompleteQuest(quest);
	end
	player:EndEvent();
end
