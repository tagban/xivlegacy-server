require ("global")
require ("quest")

--[[

Quest Script

Name: 	By Fire Reborn
Code: 	Com0u7
Id: 	111807
Prereq: Com0u6 complete, level 25; not sworn to any Grand Company.

Official enlistment. Flame Lieutenant Aubrey asks a recruit to swear sole
allegiance to the Immortal Flames: doing so ends any recruit standing with
the other companies and makes you a Private Third Class (rank 11), with the
company's full shop, chocobo stables and promotions open to you. He then
offers an overview of a member's duties. Done in that one talk.

]]

SEQ_000					= 0;

AUBREY					= 1500198;
COMPANY					= 3;
RANK_PRIVATE_THIRD		= 11;

function onStart(player, quest)
	quest:StartSequence(SEQ_000);
end

function onFinish(player, quest)
end

function onStateChange(player, quest, sequence)
	if (sequence == SEQ_ACCEPT) then
		quest:SetENpc(AUBREY, QFLAG_TALK);
	elseif (sequence == SEQ_000) then
		-- Accepted, but the talk ended before the quest did (a disconnect
		-- during the closing scene, #969): AUBREY finishes it.
		quest:SetENpc(AUBREY, QFLAG_REWARD);
	end
end

-- The closing scene, the EXP and the completion: after the enlistment,
-- or from SEQ_000 when a disconnect cut the talk short (#969).
local function finish(player, quest)
	callClientFunction(player, "delegateEvent", player, quest, "processEventAubreyEnd");
	player:EndEvent();
	-- The offer window promises this EXP (#736).
	player:AddExp(QuestExp(quest:GetQuestId()), player.charaWork.parameterSave.state_mainSkill[0], 0);
	player:CompleteQuest(quest);
end

function onTalk(player, quest, npc)
	if (quest:getSequence() == SEQ_ACCEPT and npc:GetActorClassId() == AUBREY) then
		local sworn = callClientFunction(player, "delegateEvent", player, quest, "processEventAubreyStart");
		if (sworn == 1) then
			player:AcceptQuest(quest, true);
			player:JoinGC(COMPANY);
			player:SetGCRank(COMPANY, RANK_PRIVATE_THIRD);
			finish(player, quest);
			return;
		end
	elseif (quest:getSequence() == SEQ_000 and npc:GetActorClassId() == AUBREY) then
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
