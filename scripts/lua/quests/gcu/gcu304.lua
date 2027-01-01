require ("global")
require ("quest")

--[[

Quest Script

Name: 	When Alchemists Cry
Code: 	Gcu304
Id: 	111820
Prereq: Level 45, a sworn member of the Immortal Flames (company_gate in quest_offers.rs).

The Amalj'aa have fortified Zahar'ak in Southern Thanalan, and their war
drakes broke the Flames sent to besiege it. Berthar of the Phrontistery has
brewed the Tears of Nymeia, a poison deadly to scalekin, and asks you to mix
it into the drakes' feed. Jandonaut Fouillel, the Flame sergeant watching
Zahar'ak from Camp Broken Water, tells you where the fetid piles lie. When
you report back he asks after a great fire his dying friend Frederyk spoke
of, then guesses who poisoned the drakes: Berthar, Frederyk's friend, who
broke his healer's oath for vengeance. Jandonaut pays you all the same.

The client script (gcu304) names the events; seed 167 holds Jandonaut and
the three feed piles at Zahar'ak.

]]

-- Sequence Numbers
SEQ_000	= 0;	-- Speak with Jandonaut Fouillel at Camp Broken Water.
SEQ_010	= 10;	-- Mix the Tears of Nymeia into the drake feed at Zahar'ak.
SEQ_015	= 15;	-- Report to Jandonaut.

-- Quest Actors
BERTHAR					= 1001075;
JANDONAUT				= 1001699;	-- Flame Sergeant Jandonaut Fouillel

-- Triggers
FEED_PILES = {							-- each poisoned once, by flag
	[1090355] = 0,	-- by the entrance
	[1090356] = 1,	-- by the entrance
	[1090357] = 2,	-- among the structures beyond
};
FEED_TOTAL				= 3;

-- Key items
TEARS_OF_NYMEIA			= 11000412;	-- Berthar's poison

-- Counters
COUNTER_POISONED		= 0;

-- Rewards (the client's reward sheet row: EXP tier 5 in slot 1, seals in slot 5)
REWARD_SEALS			= 700;
COMPANY					= 3;

function onStart(player, quest)
	quest:StartSequence(SEQ_000);
end

function onFinish(player, quest, completed)
	returnQuestItems(player, quest, completed);
end

function onStateChange(player, quest, sequence)
	if (sequence == SEQ_ACCEPT) then
		quest:SetENpc(BERTHAR, QFLAG_TALK);
		return;
	end

	quest:SetENpc(BERTHAR);
	-- All piles poisoned and still at SEQ_010 only when an older disconnect
	-- cut the last one's step off (#969): Jandonaut finishes it.
	local fed = sequence == SEQ_010 and quest:GetData():GetCounter(COUNTER_POISONED) >= FEED_TOTAL;
	quest:SetENpc(JANDONAUT, (sequence == SEQ_000 and QFLAG_TALK) or ((sequence == SEQ_015 or fed) and QFLAG_REWARD) or QFLAG_NONE);
	if (sequence == SEQ_010) then
		for pile in pairs(FEED_PILES) do
			quest:SetENpc(pile, QFLAG_PUSH, false, true);
		end
	end
end

function onTalk(player, quest, npc)
	local sequence = quest:GetSequence();
	local classId = npc:GetActorClassId();

	-- An older save with every pile poisoned at SEQ_010 (#969): take the
	-- step now and go on to the finish below.
	if (classId == JANDONAUT and sequence == SEQ_010
		and quest:GetData():GetCounter(COUNTER_POISONED) >= FEED_TOTAL) then
		quest:StartSequence(SEQ_015);
		sequence = SEQ_015;
	end

	if (classId == BERTHAR and sequence == SEQ_ACCEPT) then
		-- the war drakes of Zahar'ak, and the Tears of Nymeia
		local accepted = callClientFunction(player, "delegateEvent", player, quest, "processEventBERTHARStart");
		if (accepted == 1) then
			player:AcceptQuest(quest, true);
			player:GetItemPackage(INVENTORY_KEYITEMS):AddItem(TEARS_OF_NYMEIA, 1, 1);
		end
	elseif (classId == BERTHAR) then
		callClientFunction(player, "delegateEvent", player, quest, "processEvent_000");
	elseif (classId == JANDONAUT and sequence == SEQ_000) then
		-- Zahar'ak entrenched, and where the drake feed lies
		callClientFunction(player, "delegateEvent", player, quest, "processEvent_005");
		quest:StartSequence(SEQ_010);
	elseif (classId == JANDONAUT and sequence == SEQ_010) then
		callClientFunction(player, "delegateEvent", player, quest, "processEvent_005_01");
	elseif (classId == JANDONAUT and sequence == SEQ_015) then
		-- the great fire, and Berthar's broken oath
		callClientFunction(player, "delegateEvent", player, quest, "processEvent_015");
		callClientFunction(player, "delegateEvent", player, quest, "sqrwa", QuestExp(quest:GetQuestId()), 1, 1, 5);
		player:GetItemPackage(INVENTORY_KEYITEMS):RemoveItem(TEARS_OF_NYMEIA, 1);
		player:AddExp(QuestExp(quest:GetQuestId()), player.charaWork.parameterSave.state_mainSkill[0], 0);
		player:AddSeals(COMPANY, REWARD_SEALS);
		player:EndEvent();
		player:CompleteQuest(quest);
		return;
	end

	player:EndEvent();
	quest:UpdateENPCs();
end

function onPush(player, quest, npc)
	local classId = npc:GetActorClassId();
	local flag = FEED_PILES[classId];

	if (flag ~= nil and quest:GetSequence() == SEQ_010) then
		if (quest:GetData():GetFlag(flag)) then
			callClientFunction(player, "delegateEvent", player, quest, "processEvent_010_02");
		elseif (callClientFunction(player, "delegateEvent", player, quest, "processEvent_010") == 1) then
			quest:GetData():SetFlag(flag);
			local poisoned = quest:GetData():IncCounter(COUNTER_POISONED);
			if (poisoned >= FEED_TOTAL) then
				-- The last one and the next step land together, before the
				-- count's scene (#969).
				quest:StartSequence(SEQ_015);
			end
			-- You poisoned the drake feed! (poisoned of total)
			callClientFunction(player, "delegateEvent", player, quest, "processEvent_010_01", poisoned, FEED_TOTAL);
			if (poisoned >= FEED_TOTAL) then
				attentionMessage(player, 25225, quest:GetQuestId()); -- Objectives complete!
			end
		end
	end

	player:EndEvent();
	quest:UpdateENPCs();
end

-- The journal's Quest Items (#995): slot 1 lists the tears (TEARS_OF_NYMEIA) while held.
function getJournalInformation(player, quest)
	return player:GetItemPackage(INVENTORY_KEYITEMS):HasItem(TEARS_OF_NYMEIA) and 1 or 0, 0, 0, 0, 0;
end

function getJournalMapMarkerList(player, quest)
end
