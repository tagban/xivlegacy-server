require ("global")
require ("quest")

--[[

Quest Script

Name: 	Kindling a Flame
Code: 	Com0u2
Id: 	111802
Prereq: Com0u1 complete; not sworn to another Grand Company.

Interim enlistment in the Immortal Flames. Flame Lieutenant Aubrey explains the
company and its seals and asks whether you'll join as a recruit; a yes
makes you one (the GC status window opens with your first 250
Flame Seals) and the quest is done in that one talk. Recruits may still
try the other companies' programs until they swear to one (Com0u7).

]]

SEQ_000					= 0;

AUBREY					= 1500198;
COMPANY					= 3;
RECRUIT_SEALS			= 250;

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

-- The closing scene, the EXP, the seals and the completion: after the
-- enlistment, or from SEQ_000 when a disconnect cut the talk short (#969).
local function finish(player, quest)
	callClientFunction(player, "delegateEvent", player, quest, "processEventAUBREYFinal");
	player:EndEvent();
	-- The offer window promises this EXP (#736).
	player:AddExp(QuestExp(quest:GetQuestId()), player.charaWork.parameterSave.state_mainSkill[0], 0);
	-- The recruit's seals are paid together with the completion.
	player:AddSeals(COMPANY, RECRUIT_SEALS);
	player:CompleteQuest(quest);
end

function onTalk(player, quest, npc)
	if (quest:getSequence() == SEQ_ACCEPT and npc:GetActorClassId() == AUBREY) then
		local joined = callClientFunction(player, "delegateEvent", player, quest, "processEventAUBREYStart");
		if (joined == 1) then
			player:AcceptQuest(quest, true);
			player:JoinGC(COMPANY);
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
