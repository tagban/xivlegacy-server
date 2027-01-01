require ("global")
require ("quest")
-- Drop-gate fixture: a kill hands over the story item, but only on a lucky
-- roll (one in six after the third kill, as Gcu301).
GIVER = 1000367;
FOE = 2206606;
ITEM = 11000096;
SEQ_000 = 0;
SEQ_010 = 10;

function onStart(player, quest) quest:StartSequence(SEQ_000); end
function onFinish(player, quest, completed) end
function onStateChange(player, quest, sequence)
	quest:SetENpc(GIVER, (sequence == SEQ_000) and QFLAG_NONE or QFLAG_TALK);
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
function onKillBNpc(player, quest, bnpc)
	if (quest:GetSequence() == SEQ_000 and bnpc == FOE and math.random(6) == 1) then
		player:GetItemPackage(INVENTORY_KEYITEMS):AddItem(ITEM, 1, 1);
		quest:StartSequence(SEQ_010);
	end
end
