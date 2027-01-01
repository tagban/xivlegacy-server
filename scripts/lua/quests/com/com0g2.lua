require ("global")
require ("quest")

--[[

Quest Script

Name: 	Why Did It Have to Be Snakes
Code: 	Com0g2
Id: 	111602
Prereq: Com0g1 complete; not sworn to another Grand Company.

Interim enlistment in the Order of the Twin Adder. Serpent Lieutenant Fulke explains the
company and its seals and asks whether you'll join as a recruit; a yes
makes you one (the GC status window opens with your first 250
Serpent Seals) and the quest is done in that one talk. Recruits may still
try the other companies' programs until they swear to one (Com0g7).

]]

SEQ_000					= 0;

FULKE					= 1500200;
COMPANY					= 2;
RECRUIT_SEALS			= 250;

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

-- The closing scene, the EXP, the seals and the completion: after the
-- enlistment, or from SEQ_000 when a disconnect cut the talk short (#969).
local function finish(player, quest)
	callClientFunction(player, "delegateEvent", player, quest, "processEventFulkeEnd");
	player:EndEvent();
	-- The offer window promises this EXP (#736).
	player:AddExp(QuestExp(quest:GetQuestId()), player.charaWork.parameterSave.state_mainSkill[0], 0);
	-- The recruit's seals are paid together with the completion.
	player:AddSeals(COMPANY, RECRUIT_SEALS);
	player:CompleteQuest(quest);
end

function onTalk(player, quest, npc)
	if (quest:getSequence() == SEQ_ACCEPT and npc:GetActorClassId() == FULKE) then
		local joined = callClientFunction(player, "delegateEvent", player, quest, "processEventFulkeStart");
		if (joined == 1) then
			player:AcceptQuest(quest, true);
			player:JoinGC(COMPANY);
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
