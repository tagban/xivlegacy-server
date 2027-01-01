require ("global")
require ("quest")

--[[

Quest Script

Name: 	Serenity, Purity, Sanctity
Code: 	Com0g7
Id: 	111607
Prereq: Com0g6 complete, level 25; not sworn to any Grand Company.

Official enlistment. Serpent Lieutenant Fulke asks a recruit to swear sole
allegiance to the Order of the Twin Adder: doing so ends any recruit standing with
the other companies and makes you a Private Third Class (rank 11), with the
company's full shop, chocobo stables and promotions open to you. He then
offers an overview of a member's duties. Done in that one talk.

]]

SEQ_000					= 0;

FULKE					= 1500200;
COMPANY					= 2;
RANK_PRIVATE_THIRD		= 11;

function onStart(player, quest)
	quest:StartSequence(SEQ_000);
end

function onFinish(player, quest)
end

function onStateChange(player, quest, sequence)
	if (sequence == SEQ_ACCEPT) then
		quest:SetENpc(FULKE, QFLAG_TALK);
	elseif (sequence == SEQ_000) then
		-- Accepted, but the talk ended before the quest did (a disconnect
		-- during the closing scene, #969): FULKE finishes it.
		quest:SetENpc(FULKE, QFLAG_REWARD);
	end
end

-- The closing scene, the EXP and the completion: after the enlistment,
-- or from SEQ_000 when a disconnect cut the talk short (#969).
local function finish(player, quest)
	callClientFunction(player, "delegateEvent", player, quest, "processEventFulkeEnd");
	player:EndEvent();
	-- The offer window promises this EXP (#736).
	player:AddExp(QuestExp(quest:GetQuestId()), player.charaWork.parameterSave.state_mainSkill[0], 0);
	player:CompleteQuest(quest);
end

function onTalk(player, quest, npc)
	if (quest:getSequence() == SEQ_ACCEPT and npc:GetActorClassId() == FULKE) then
		local sworn = callClientFunction(player, "delegateEvent", player, quest, "processEventFulkeStart");
		if (sworn == 1) then
			player:AcceptQuest(quest, true);
			player:JoinGC(COMPANY);
			player:SetGCRank(COMPANY, RANK_PRIVATE_THIRD);
			finish(player, quest);
			return;
		end
	elseif (quest:getSequence() == SEQ_000 and npc:GetActorClassId() == FULKE) then
		-- The enlistment is saved; the closing scene, the EXP and the
		-- completion are what's left (#969).
		finish(player, quest);
		return;
	end
	player:EndEvent();
end

function getJournalInformation(player, quest)
	return 0, 0, 0, 0, 0;
end

function getJournalMapMarkerList(player, quest)
end
