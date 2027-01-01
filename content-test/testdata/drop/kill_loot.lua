require ("global")
require ("quest")
-- Drop-gate fixture: every kill drops a sellable egg while the quest is
-- open, and the kill doesn't move the quest. That's loot, not a payout a
-- retake pays again.
GIVER = 1000367;
FOE = 2206606;
EGG = 10012012;
SEQ_000 = 0;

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
	elseif (sequence == SEQ_000) then
		player:CompleteQuest(quest);
	end
	player:EndEvent();
end
function onKillBNpc(player, quest, bnpc)
	if (bnpc == FOE) then
		player:GetItemPackage(INVENTORY_NORMAL):AddItem(EGG, 1, 1);
	end
end
