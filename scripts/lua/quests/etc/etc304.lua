require ("global")
require ("quest")

--[[

Quest Script

Name: 	Living on a Prayer
Code: 	Etc304
Id: 	110869
Prereq: Level 45, any company's To Kill a Raven (Gc?107; ANY_OF_PREREQUISITES
		in quest_offers.rs).

Louisoix, at Apkallus Falls, tells you Dalamud still falls though Nael van
Darnus is dead. He would summon the Twelve: you are to make a pilgrimage to
the thirteen divine symbols he raised across the land (Nald'thal has two)
and, at each, target the symbol and /pray. Yda and Papalymo find you at the
first, Thancred at Arrzaneth Ossuary, Gaius van Baelsar at the Fury's Gaze,
Y'shtola in Limsa Lominsa, and Louisoix and Urianger at the last, in Mor
Dhona. Each prayer gives back an anima ("1 anima recovered. You currently have N."
is the client's own closing line). Done, The Raven, Nevermore (Sum6w0) opens
at the Gridania airship landing. Experience only.

Client text sheet 10448 (English rows 28/D7), journal steps 562-577
(0B/45/08/34). The marks are the client's Pray12Gods map objects
(1080123-1080135, "Mark of the ..."); they stand where each zone's layout
puts its 12shin_<god> marker and are bound (server_eventnpc_mapobj) to the
layout group that holds the god's stone, which is what lights its symbol. The client's processEventPray takes the god's
index and plays the story scene for 11 (the Matron: Yda and Papalymo),
10 (the Dusk Trader: Thancred), 1 (the Fury: Gaius), 5 (the Navigator:
Y'shtola) and 3 (the Scholar: the finale); 13 is the Dawn Trader.

Our choices: the marks are prayed in the journal's order, one at a time
(the next is the only one that takes the prayer); the companies' lead-in
talks (processEventLim/Gri/Uld) are not given, since the officers' own
scripts (promotions) would lose their talk to an offer.

]]

-- Sequence Numbers: one per stretch of the journal, each ending at a scene
SEQ_000	= 0;	-- Pray at the Mark of the Matron, before Stillglade Fane.
SEQ_010	= 10;	-- The Keeper, the Builder, the Destroyer, the Warden, the Traders.
SEQ_020	= 20;	-- Pray at the Mark of the Fury, the Fury's Gaze.
SEQ_030	= 30;	-- The Lover, the Wanderer, the Navigator.
SEQ_040	= 40;	-- The Spinner, the Scholar.

-- Quest Actors
LOUISOIX				= 1060022;

-- The marks, in the journal's order: class, the god's index in the client's
-- processEventPray, and the sequence the prayer belongs to.
MARKS = {
	{ class = 1080134, god = 11, seq = SEQ_000 },	-- Nophica, the Matron (206)
	{ class = 1080135, god = 12, seq = SEQ_010 },	-- Althyk, the Keeper (151)
	{ class = 1080129, god = 7,  seq = SEQ_010 },	-- Byregot, the Builder (153)
	{ class = 1080130, god = 8,  seq = SEQ_010 },	-- Rhalgr, the Destroyer (171)
	{ class = 1080131, god = 9,  seq = SEQ_010 },	-- Azeyma, the Warden (171)
	{ class = 1080132, god = 13, seq = SEQ_010 },	-- Nald, the Dawn Trader (209)
	{ class = 1080133, god = 10, seq = SEQ_010 },	-- Thal, the Dusk Trader (209)
	{ class = 1080123, god = 1,  seq = SEQ_020 },	-- Halone, the Fury (148)
	{ class = 1080124, god = 2,  seq = SEQ_030 },	-- Menphina, the Lover (144)
	{ class = 1080128, god = 6,  seq = SEQ_030 },	-- Oschon, the Wanderer (135)
	{ class = 1080127, god = 5,  seq = SEQ_030 },	-- Llymlaen, the Navigator (230)
	{ class = 1080126, god = 4,  seq = SEQ_040 },	-- Nymeia, the Spinner (128)
	{ class = 1080125, god = 3,  seq = SEQ_040 },	-- Thaliak, the Scholar (190)
};

COUNTER_PRAYED			= 0;	-- marks prayed at so far
ANIMA_PER_PRAYER		= 1;	-- each prayer restores an anima

-- Quest Markers (the client's six for this quest, one per stretch)
MRKR_FIRST				= 11086901;

-- Reward (the client's reward sheet row: EXP tier 6 in slot 1, nothing else)

local function prayed(quest)
	return quest:GetData():GetCounter(COUNTER_PRAYED);
end

-- The mark the pilgrimage stands at, or nil once all are done.
local function nextMark(quest)
	return MARKS[prayed(quest) + 1];
end

-- The last mark, where the pilgrimage ends.
local LAST_MARK = MARKS[#MARKS].class;

-- Louisoix's summons, then the reward. Nothing is saved until the end, so
-- a disconnect during either window leaves the step to do again (#969).
local function finish(player, quest)
	-- The client's sqrwa runs this quest's processAfterQuestRewardWidget
	-- itself after the widget (the line that Sum6w0 can now be started);
	-- calling it again from here showed that line twice.
	callClientFunction(player, "delegateEvent", player, quest, "sqrwa", QuestExp(quest:GetQuestId()), 1, 1);
	player:EndEvent();
	player:AddExp(QuestExp(quest:GetQuestId()), player.charaWork.parameterSave.state_mainSkill[0], 0);
	player:CompleteQuest(quest);
end

function onStart(player, quest)
	quest:StartSequence(SEQ_000);
end

function onFinish(player, quest)
end

function onStateChange(player, quest, sequence)
	if (sequence == SEQ_ACCEPT) then
		quest:SetENpc(LOUISOIX, QFLAG_TALK);
		return;
	end

	local mark = nextMark(quest);
	if (mark ~= nil) then
		-- talk shows the mark's line; /pray at it is the step
		quest:SetENpc(mark.class, QFLAG_TALK, true, false, true);
	else
		-- Every mark prayed at, but the quest still open: the last prayer's
		-- scenes were cut short (#969). A talk at the last mark finishes.
		quest:SetENpc(LAST_MARK, QFLAG_REWARD);
	end
end

function onTalk(player, quest, npc, eventName)
	local classId = npc:GetActorClassId();

	if (not player:HasQuest(quest)) then
		if (classId == LOUISOIX) then
			-- Dalamud still falls; will you summon the Twelve? (1 = yes)
			local accepted = callClientFunction(player, "delegateEvent", player, quest, "processEventStart", 0);
			if (accepted == 1) then
				player:AcceptQuest(quest, true);
				callClientFunction(player, "delegateEvent", player, quest, "processEventTutorial");
			end
		end
		player:EndEvent();
		return;
	end

	local mark = nextMark(quest);
	if (mark ~= nil and classId == mark.class) then
		-- "The mark of the ... shines brilliantly."
		callClientFunction(player, "delegateEvent", player, quest, "processEventHiseki");
	elseif (mark == nil and classId == LAST_MARK) then
		finish(player, quest);
		return;
	end
	player:EndEvent();
	quest:UpdateENPCs();
end

function onEmote(player, quest, npc, emote, eventName)
	local mark = nextMark(quest);
	if (mark == nil or npc:GetActorClassId() ~= mark.class) then
		player:EndEvent();
		return;
	end

	local count = prayed(quest) + 1;
	quest:GetData():IncCounter(COUNTER_PRAYED);
	-- each prayer gives an anima back: "1 anima recovered. You currently
	-- have N." closes the event
	local anima = player:GainAnima(ANIMA_PER_PRAYER);
	-- the prayer: the mark's glow, or its scene, and the power awakened
	callClientFunction(player, "delegateEvent", player, quest, "processEventPray", mark.god, ANIMA_PER_PRAYER, anima);

	local after = MARKS[count + 1];
	if (after == nil) then
		-- the last mark: Louisoix's summons, then the reward
		finish(player, quest);
		return;
	end

	player:EndEvent();
	if (after.seq ~= quest:GetSequence()) then
		quest:StartSequence(after.seq);
	else
		quest:UpdateENPCs();
	end
end

function getJournalInformation(player, quest)
	return prayed(quest), #MARKS, 0, 0, 0;
end

-- The journal's step (#995): the client has one per mark, 5 apart, naming
-- the next mark to pray at; the last (60) stays up if the final scenes were
-- cut short.
function getJournalStep(player, quest)
	return 5 * math.min(prayed(quest), #MARKS - 1);
end

function getJournalMapMarkerList(player, quest)
	return MRKR_FIRST + math.floor(quest:GetSequence() / 10);
end
