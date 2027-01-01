require ("global")
require ("quest")
-- Drop-gate fixture: the offer is guarded by `not player:HasQuest(quest)`,
-- as many side quests are. The story item comes at SEQ_000.
GIVER = 1000367;
ITEM = 11000096;
SEQ_000 = 0;
SEQ_010 = 10;

function onStart(player, quest) quest:StartSequence(SEQ_000); end
function onFinish(player, quest, completed) end
function onStateChange(player, quest, sequence)
	quest:SetENpc(GIVER, QFLAG_TALK);
end
function onTalk(player, quest, npc)
	local sequence = quest:getSequence();
	if (not player:HasQuest(quest)) then
		if (callClientFunction(player, "delegateEvent", player, quest, "offer") == 1) then
			player:AcceptQuest(quest);
		end
	elseif (sequence == SEQ_000) then
		player:GetItemPackage(INVENTORY_KEYITEMS):AddItem(ITEM, 1, 1);
		quest:StartSequence(SEQ_010);
	elseif (sequence == SEQ_010) then
		player:GetItemPackage(INVENTORY_KEYITEMS):RemoveItem(ITEM, 1);
		player:CompleteQuest(quest);
	end
	player:EndEvent();
end
-- SEQ_ACCEPT: on offer
