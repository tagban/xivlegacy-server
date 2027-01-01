require ("global")
require ("quest")

--[[

Quest Script

Name:	Spanning the Spectrum
Code:	Wdk306
Id:	110302
Prereq: Level 36, Carpenter, Wdk300

Marcelloix means to take the children on an outing into the forest and
asks you to look after them while he gets leave. In the Acorn Orchard
they are making fairweather fetishes against rain (wdk30610); make one
and give it to Nicoliaux, and Marcelloix
comes back with leave granted (wdk30620). Nonolato at the Quiver's Hold
sends you to Wybir at Quarrymill to clear the way (processEvent023, 025).
A'naidjaa hears the way is safe and Marcelloix asks you along
(wdk30630). At the Mirror the children arrive (wdk30640), the rain comes
and everyone draws (wdk30650), Ryd asks you to draw for him
(processEvent055), and you wake Marcelloix to give him the drawings
(wdk30660), which ends back at the Oak Atrium with 36,000 gil and 3,600
experience.

Marcelloix ships stripped in 1.23b; the data gives him a class path and a
spot in the Oak Atrium. The bank of the Mirror (1091107) is a ??? object
where the Mirror cuts are staged: wdk30640 opens at (489.3, 15.9, -126.5)
in zone 150 (#1007; it was a guess on the ledge near (204, -400), #746).
The orchard is Wdk200's push circle (1091100). In the client the
fetish is a requested-items synthesis; here it is a quest recipe
(questrecipes/wdk.lua), and Nicoliaux checks for the fetish and takes it. Wybir's fight while you craft arrows (says 142-146) was a
duty; it is not run here, and her briefing moves straight on. The
children have no actors at the orchard (bar Nicoliaux), so their lines
there are left out. At the Mirror they and Marcelloix have spawns where
the cuts place them (#1007): the children on the bank as wdk30650 opens,
Marcelloix dozing where wdk30660 opens. After wdk30640 you speak with each
child (one line each, processEvent040_2-7) and the sixth line leads into
wdk30650; then the children talk about their drawings (050_3-7),
Marcelloix dozes (050_2), Ryd asks for your drawing (processEvent055), and
you rouse Marcelloix for wdk30660. The client's scripts don't say which
child says which line; the cuts' cast order is used (Sansa, Powle,
Nicoliaux, Aunillie, Elyn, Ryd), and the English lines fit it: in each
fetish set the third line is a boy's (Powle), the fourth is where
Nicoliaux takes your fetish (S002_4), and the last stutters, as Ryd does
in Wdk300 and in processEvent055.

Journal: rows 127-136 of the quest journal sheet. Map markers: see MARKERS.

]]

-- Sequence Numbers
SEQ_000	= 0;   -- Find the children in the Acorn Orchard.
SEQ_010	= 10;  -- Make a fairweather fetish.
SEQ_020	= 20;  -- Speak with Nonolato.
SEQ_023	= 23;  -- Meet Wybir at Quarrymill.
SEQ_030	= 30;  -- Report to A'naidjaa.
SEQ_040	= 40;  -- Go to the Mirror.
SEQ_045	= 45;  -- The children have arrived: speak with each of them.
SEQ_050	= 50;  -- Speak with the children about their drawings.
SEQ_055	= 55;  -- Rouse Marcelloix and give him your drawing.

-- Actor Class Ids
ENPC_ANAIDJAA		= 1000465;
ENPC_HABREHAM		= 1000621;
ENPC_DECIMA			= 1000622;
ENPC_CHALYO_TAMLYO	= 1000623;
ENPC_CAPLAN			= 1000822;
ENPC_ULMHYLT		= 1000823;
ENPC_NICOLIAUX		= 1000409;
ENPC_NONOLATO		= 1000463;
ENPC_WYBIR			= 1000556;
ENPC_MARCELLOIX		= 1000596;
ENPC_ORCHARD		= 1091100; -- push circle in the Acorn Orchard (Wdk200's)
ENPC_MIRROR			= 1091107; -- ??? on the bank of the Mirror
ENPC_POWLE			= 1000238;
ENPC_SANSA			= 1000239;
ENPC_AUNILLIE		= 1000410;
ENPC_ELYN			= 1000411;
ENPC_RYD			= 1000412;

MIRROR_ZONE			= 150;

-- The children at the Mirror, in the cuts' cast order, with their line
-- after wdk30640 (SEQ_045) and about their drawings (SEQ_050). Ryd's
-- drawing talk is processEvent055 itself. Speakers by cast order (header).
CHILDREN = {
	{ id = ENPC_SANSA,		flag = 0, arrived = "processEvent040_2", drawing = "processEvent050_3" },
	{ id = ENPC_POWLE,		flag = 1, arrived = "processEvent040_3", drawing = "processEvent050_4" },
	{ id = ENPC_NICOLIAUX,	flag = 2, arrived = "processEvent040_4", drawing = "processEvent050_5" },
	{ id = ENPC_AUNILLIE,	flag = 3, arrived = "processEvent040_5", drawing = "processEvent050_6" },
	{ id = ENPC_ELYN,		flag = 4, arrived = "processEvent040_6", drawing = "processEvent050_7" },
	{ id = ENPC_RYD,		flag = 5, arrived = "processEvent040_7", drawing = nil },
};

ITEM_FAIRWEATHER_FETISH	= 11000065; -- crafted, normal bag

REWARD_GIL	= 36000;
REWARD_EXP	= 3600;

ORCHARD_SPOT = { 206, -36.0, 8.0, -1256.0, 0.0 };
MARCELLOIX_SPOT = { 206, 1.5, 8.75, -1259.5, -1.57 };
WYBIR_SPOT = { 154, 1443.0, -13.32, 878.0, -0.7 };
-- Where the cuts leave you (#1007): on the bank among the children after
-- wdk30640 (wdk30650's opening), by the dozing Marcelloix after wdk30650
-- (wdk30660's opening).
BANK_SPOT = { 150, 497.98, 15.28, -121.78, 1.27 };
DOZE_SPOT = { 150, 461.56, 18.79, -118.38, 1.72 };
ATRIUM_SPOT = { 206, 13.5, 8.75, -1265.2, -1.5 };

-- Guild chatter, speakers picked by the lines' content.
TALKS = {
	[SEQ_000] = {
		[ENPC_ANAIDJAA] = "processEvent005_2",
		[ENPC_DECIMA] = "processEvent005_3",
		[ENPC_CAPLAN] = "processEvent005_4",
		[ENPC_HABREHAM] = "processEvent005_5",
		[ENPC_CHALYO_TAMLYO] = "processEvent005_6",
		[ENPC_ULMHYLT] = "processEvent005_7",
	},
	[SEQ_010] = { [ENPC_ANAIDJAA] = "processEvent005_2" },
	[SEQ_020] = { [ENPC_ANAIDJAA] = "processEvent020_1" },
	[SEQ_023] = {
		[ENPC_ANAIDJAA] = "processEvent020_1",
		[ENPC_NONOLATO] = "processEvent023_1",
	},
	[SEQ_040] = {
		[ENPC_ANAIDJAA] = "processEvent030_2",
		[ENPC_DECIMA] = "processEvent030_3",
		[ENPC_CAPLAN] = "processEvent030_4",
		[ENPC_HABREHAM] = "processEvent030_5",
	},
};

MAIN = {
	[SEQ_000] = { ENPC_ORCHARD, QFLAG_PUSH },
	[SEQ_010] = { ENPC_NICOLIAUX, QFLAG_TALK },
	[SEQ_020] = { ENPC_NONOLATO, QFLAG_TALK },
	[SEQ_023] = { ENPC_WYBIR, QFLAG_TALK },
	[SEQ_030] = { ENPC_ANAIDJAA, QFLAG_TALK },
	[SEQ_040] = { ENPC_MIRROR, QFLAG_TALK },
};

-- Map markers (client marker block 11030201): each points at the next
-- cutscene, wdk306<n>0 = processEvent0<n>0; steps between scenes have none.
-- The client's markers (checked in the journal map, #1007): 01/02 the
-- Acorn Orchard, 03 Nonolato, 04 Wybir at Quarrymill, 06 A'naidjaa, 07 the
-- ??? on the Mirror's bank, 08 Marcelloix there. 05 (Sthalmann, in Limsa)
-- is not this quest's.
MARKERS = {
	[SEQ_000] = 11030201;
	[SEQ_010] = 11030202;
	[SEQ_020] = 11030203;
	[SEQ_023] = 11030204;
	[SEQ_030] = 11030206;
	[SEQ_040] = 11030207;
	[SEQ_045] = 11030207;
	[SEQ_050] = 11030207;
	[SEQ_055] = 11030208;
};

function onStart(player, quest)
	quest:StartSequence(SEQ_000);
end

function onFinish(player, quest)
end

function onStateChange(player, quest, sequence)
	if (sequence == SEQ_ACCEPT) then
		quest:SetENpc(ENPC_MARCELLOIX, QFLAG_TALK);
		return;
	end
	if (TALKS[sequence] ~= nil) then
		for classId, _ in pairs(TALKS[sequence]) do
			quest:SetENpc(classId);
		end
	end
	local data = quest:GetData();
	if (sequence == SEQ_045) then
		for _, child in ipairs(CHILDREN) do
			quest:SetENpc(child.id, data:GetFlag(child.flag) and QFLAG_NONE or QFLAG_TALK);
		end
	elseif (sequence == SEQ_050) then
		for _, child in ipairs(CHILDREN) do
			quest:SetENpc(child.id, child.id == ENPC_RYD and QFLAG_TALK or QFLAG_NONE);
		end
		quest:SetENpc(ENPC_MARCELLOIX);
	elseif (sequence == SEQ_055) then
		for _, child in ipairs(CHILDREN) do
			quest:SetENpc(child.id);
		end
		-- The Oak Atrium has its own Marcelloix; the one that wakes is at
		-- the Mirror.
		if (player:GetZoneID() == MIRROR_ZONE) then
			quest:SetENpc(ENPC_MARCELLOIX, QFLAG_REWARD);
		end
	end
	if (MAIN[sequence] ~= nil) then
		if (MAIN[sequence][2] == QFLAG_PUSH) then
			quest:SetENpc(MAIN[sequence][1], QFLAG_PUSH, false, true);
		else
			quest:SetENpc(MAIN[sequence][1], MAIN[sequence][2]);
		end
	end
end

local function warpTo(player, spot)
	GetWorldManager():DoZoneChange(player, spot[1], nil, 0, 15, spot[2], spot[3], spot[4], spot[5]);
end

function childAt(classId)
	for _, child in ipairs(CHILDREN) do
		if (child.id == classId) then
			return child;
		end
	end
	return nil;
end

function allChildrenHeard(data)
	for _, child in ipairs(CHILDREN) do
		if (not data:GetFlag(child.flag)) then
			return false;
		end
	end
	return true;
end

local function afterWarpScene(player, quest, event, nextSeq, spot)
	callClientFunction(player, "delegateEvent", player, quest, event);
	quest:StartSequence(nextSeq);
	player:EndEvent();
	warpTo(player, spot);
end

function onTalk(player, quest, npc, eventName)
	local npcClassId = npc.GetActorClassId();
	local seq = quest:GetSequence();
	local bag = player:GetItemPackage(INVENTORY_NORMAL);

	if (seq == SEQ_ACCEPT and npcClassId == ENPC_MARCELLOIX) then
		-- The outing; watch the children (1 = accepted). Accepting ends on
		-- an after-warp fade.
		local accepted = callClientFunction(player, "delegateEvent", player, quest, "processEventMarcelloixStart");
		if (accepted == 1) then
			player:AcceptQuest(quest);
			player:EndEvent();
			warpTo(player, MARCELLOIX_SPOT);
			return;
		end
		player:EndEvent();
		return;
	elseif (npcClassId == ENPC_NICOLIAUX and seq == SEQ_010) then
		if (bag:HasItem(ITEM_FAIRWEATHER_FETISH)) then
			-- He takes yours; wdk30620: Marcelloix is back with leave. It ends
			-- on an after-warp fade.
			callClientFunction(player, "delegateEvent", player, quest, "processEventS002_4");
			callClientFunction(player, "delegateEvent", player, quest, "processEvent020");
			bag:RemoveItem(ITEM_FAIRWEATHER_FETISH, 1);
			quest:StartSequence(SEQ_020);
			player:EndEvent();
			warpTo(player, ORCHARD_SPOT);
			return;
		end
		-- Not made one yet: his own fetish.
		callClientFunction(player, "delegateEvent", player, quest, "processEventS000_1");
	elseif (npcClassId == ENPC_NONOLATO and seq == SEQ_020) then
		-- Wybir is to scout the way, and asked for you.
		callClientFunction(player, "delegateEvent", player, quest, "processEvent023");
		quest:StartSequence(SEQ_023);
	elseif (npcClassId == ENPC_WYBIR and seq == SEQ_023) then
		-- Wybir's plan; it ends on an after-warp fade (the duty that
		-- followed is not run).
		afterWarpScene(player, quest, "processEvent025", SEQ_030, WYBIR_SPOT);
		return;
	elseif (npcClassId == ENPC_ANAIDJAA and seq == SEQ_030) then
		-- wdk30630: the way is safe; Marcelloix asks you along.
		callClientFunction(player, "delegateEvent", player, quest, "processEvent030");
		quest:StartSequence(SEQ_040);
	elseif (npcClassId == ENPC_MIRROR and seq == SEQ_040) then
		-- wdk30640: the children arrive at the Mirror.
		afterWarpScene(player, quest, "processEvent040", SEQ_045, BANK_SPOT);
		return;
	elseif (seq == SEQ_045 and childAt(npcClassId) ~= nil) then
		-- Each child's line; after the sixth, wdk30650: rain, and drawing.
		local child = childAt(npcClassId);
		local data = quest:GetData();
		callClientFunction(player, "delegateEvent", player, quest, child.arrived);
		data:SetFlag(child.flag);
		if (allChildrenHeard(data)) then
			-- The step lands before the scene, so a disconnect during it
			-- loses only the scene (#969): Ryd has the icon at SEQ_050.
			quest:StartSequence(SEQ_050);
			callClientFunction(player, "delegateEvent", player, quest, "processEvent050");
			player:EndEvent();
			warpTo(player, DOZE_SPOT);
			return;
		end
	elseif (seq == SEQ_050 and npcClassId == ENPC_RYD) then
		-- Ryd wants a drawing: pick a color and a subject.
		callClientFunction(player, "delegateEvent", player, quest, "processEvent055");
		quest:StartSequence(SEQ_055);
	elseif (seq == SEQ_050 and childAt(npcClassId) ~= nil) then
		callClientFunction(player, "delegateEvent", player, quest, childAt(npcClassId).drawing);
	elseif (seq == SEQ_050 and npcClassId == ENPC_MARCELLOIX and player:GetZoneID() == MIRROR_ZONE) then
		-- dozing off
		callClientFunction(player, "delegateEvent", player, quest, "processEvent050_2");
	elseif (seq == SEQ_055 and childAt(npcClassId) ~= nil) then
		-- give your drawing to Marcelloix
		callClientFunction(player, "delegateEvent", player, quest, "processEvent055_2");
	elseif (npcClassId == ENPC_MARCELLOIX and seq == SEQ_055 and player:GetZoneID() == MIRROR_ZONE) then
		-- wdk30660: Marcelloix wakes to the drawings; thanks and payment.
		-- It ends on an after-warp fade, back in the Oak Atrium.
		callClientFunction(player, "delegateEvent", player, quest, "processEvent060");
		-- No reward window (#664): the 1.23b client has no reward rows for this quest.
		player:AddExp(REWARD_EXP, player.charaWork.parameterSave.state_mainSkill[0], 0);
		player:AddGil(REWARD_GIL);
		player:CompleteQuest(quest);
		player:EndEvent();
		warpTo(player, ATRIUM_SPOT);
		return;
	elseif (TALKS[seq] ~= nil and TALKS[seq][npcClassId] ~= nil) then
		callClientFunction(player, "delegateEvent", player, quest, TALKS[seq][npcClassId]);
	end

	quest:UpdateENPCs();
	player:EndEvent();
end

function onPush(player, quest, npc, eventName)
	local npcClassId = npc.GetActorClassId();
	local seq = quest:GetSequence();

	if (npcClassId == ENPC_ORCHARD and seq == SEQ_000) then
		-- wdk30610: the children and their fetishes. After-warp.
		afterWarpScene(player, quest, "processEvent010", SEQ_010, ORCHARD_SPOT);
		return;
	end
	player:EndEvent();
end

-- The journal's Quest Items (#995): slot 2 is 10 while the fetish is in the
-- bag (the client lists it for exactly 10). Slot 1 (11000066) has no item
-- in this script.
function getJournalInformation(player, quest)
	return 0, player:GetItemPackage(INVENTORY_NORMAL):HasItem(ITEM_FAIRWEATHER_FETISH, 1) and 10 or 0, 0, 0, 0;
end

function getJournalMapMarkerList(player, quest)
	return MARKERS[quest:GetSequence()];
end
