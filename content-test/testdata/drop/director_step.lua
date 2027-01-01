require ("global")
require ("quest")
-- Drop-gate fixture: a director (a duty's end) starts SEQ_010, where the
-- story item is given. Nothing the player does in the script leaves SEQ_000.
GIVER = 1000367;
ITEM = 11000096;
SEQ_000 = 0;
SEQ_010 = 10;
SEQ_020 = 20;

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
	elseif (sequence == SEQ_010) then
		player:GetItemPackage(INVENTORY_KEYITEMS):AddItem(ITEM, 1, 1);
		quest:StartSequence(SEQ_020);
	elseif (sequence == SEQ_020) then
		player:GetItemPackage(INVENTORY_KEYITEMS):RemoveItem(ITEM, 1);
		player:CompleteQuest(quest);
	end
	player:EndEvent();
end
