require ("global")
require ("quest")

--[[

Quest Script

Name:	The Mouths of Babes
Code:	Wdk200
Id:	110300
Prereq: Level 20, Carpenter

A'naidjaa signs you on with the Carpenters' Guild and sends you out to
the Acorn Orchard to meet your first instructors: the Atrium's children
(wdk20010). They hand you a bundle of arrows for the Gods' Quiver at
Quarrymill. Wybir takes them (wdk20020) but her own bow is cracked: pick
one of three fallen branches near the hamlet and bring it to her. The
sturdy one is too stiff and the blooming one too thin; the supple one
mends the bow (processEvent025). Back at the orchard Marcelloix, the
children's real teacher, turns up late (wdk20030), and A'naidjaa pays
20,000 gil and 2,000 experience (processEvent040).

The orchard meeting is a push circle (1091100). Wybir ships stripped in
1.23b; the data gives her a class path and a spot at Quarrymill. The
branches are ??? objects (1091101-1091103). In the client the branch is
turned into a bow by a requested-items synthesis and Wybir looks at the
bow; here that is a quest recipe (questrecipes/wdk.lua).

Journal: rows 65-69 of the quest journal sheet. Map markers: see MARKERS.

]]

-- Sequence Numbers
SEQ_000	= 0;   -- Meet your instructors in the Acorn Orchard.
SEQ_010	= 10;  -- Take the children's arrows to Quarrymill.
SEQ_020	= 20;  -- Find wood to mend Wybir's bow.
SEQ_025	= 25;  -- Report to the children.
SEQ_030	= 30;  -- A'naidjaa has your reward.

-- Actor Class Ids
ENPC_ANAIDJAA		= 1000465;
ENPC_HABREHAM		= 1000621;
ENPC_DECIMA			= 1000622;
ENPC_CHALYO_TAMLYO	= 1000623;
ENPC_CAPLAN			= 1000822;
ENPC_ULMHYLT		= 1000823;
ENPC_NICOLIAUX		= 1000409;
ENPC_WYBIR			= 1000556;
ENPC_ORCHARD		= 1091100; -- push circle in the Acorn Orchard
ENPC_STURDY_BRANCH	= 1091101; -- ??? at Quarrymill
ENPC_SUPPLE_BRANCH	= 1091102;
ENPC_BLOOMING_BRANCH = 1091103;

-- Key items: the children's arrows for the Gods' Quiver, then Wybir's
-- cracked bow until the new one is made (the client's quest items, #1004).
ITEM_VIBRANT_ARROWS		= 11000026;
ITEM_SPLINTERED_BOW		= 11000061;
ITEM_ATRIUM_ARROW		= 11000067;	-- given before #1004; old saves at SEQ_010 may hold it
-- The branches go in the normal bag: they are the quest recipes' material.
ITEM_BLOOMING_BRANCH	= 11000062;
ITEM_SUPPLE_BRANCH		= 11000063;
ITEM_STURDY_BRANCH		= 11000064;
-- Crafted from the branches (requested-items synthesis, normal bag).
ITEM_BLOOMING_BOW		= 11000058;
ITEM_SUPPLE_BOW			= 11000059;
ITEM_STURDY_BOW			= 11000060;

REWARD_GIL	= 20000;
REWARD_EXP	= 2000;

-- Where the after-warp scenes leave you.
ORCHARD_SPOT = { 206, -36.0, 8.0, -1256.0, 0.0 };
WYBIR_SPOT = { 154, 1443.0, -13.32, 878.0, -0.7 };

-- The branches: the client's look and ask handlers, the key item, the
-- bow made from it, and what Wybir says of that bow (nil: the right one).
BRANCHES = {
	[ENPC_STURDY_BRANCH] = { look = "processEvent020_3_2", ask = "processEvent020_3", item = ITEM_STURDY_BRANCH, bow = ITEM_STURDY_BOW, verdict = "processEvent020_6" },
	[ENPC_SUPPLE_BRANCH] = { look = "processEvent020_4_2", ask = "processEvent020_4", item = ITEM_SUPPLE_BRANCH, bow = ITEM_SUPPLE_BOW },
	[ENPC_BLOOMING_BRANCH] = { look = "processEvent020_5_2", ask = "processEvent020_5", item = ITEM_BLOOMING_BRANCH, bow = ITEM_BLOOMING_BOW, verdict = "processEvent020_7" },
};

-- Guild chatter. The client names no speakers; the guild members are
-- picked by the lines' content.
TALKS = {
	[SEQ_000] = {
		[ENPC_ANAIDJAA] = "processEvent005_2",
		[ENPC_DECIMA] = "processEvent005_3",
		[ENPC_CAPLAN] = "processEvent005_4",
		[ENPC_ULMHYLT] = "processEvent005_5",
		[ENPC_CHALYO_TAMLYO] = "processEvent005_6",
		[ENPC_HABREHAM] = "processEvent005_7",
	},
	[SEQ_010] = {
		[ENPC_ANAIDJAA] = "processEvent010_2",
		[ENPC_NICOLIAUX] = "processEvent010_3",
	},
	[SEQ_020] = {
		[ENPC_ANAIDJAA] = "processEvent010_2",
	},
	[SEQ_025] = {
		[ENPC_ANAIDJAA] = "processEvent025_2",
		[ENPC_WYBIR] = "processEvent025_3",
	},
	[SEQ_030] = {
		[ENPC_DECIMA] = "processEvent030_2",
		[ENPC_CAPLAN] = "processEvent030_3",
		[ENPC_ULMHYLT] = "processEvent030_4",
		[ENPC_CHALYO_TAMLYO] = "processEvent030_5",
		[ENPC_HABREHAM] = "processEvent030_6",
		[ENPC_NICOLIAUX] = "processEvent030_7",
	},
};

-- Map markers (client marker block 11030001): each points at the next
-- cutscene, wdk200<n>0 = processEvent0<n>0; steps between scenes have none.
MARKERS = {
	[SEQ_000] = 11030001;
	[SEQ_010] = 11030002;
	[SEQ_020] = 11030002;
	[SEQ_025] = 11030003;
};

function onStart(player, quest)
	quest:StartSequence(SEQ_000);
end

function onFinish(player, quest, completed)
	returnQuestItems(player, quest, completed);
end

function onStateChange(player, quest, sequence)
	if (sequence == SEQ_ACCEPT) then
		quest:SetENpc(ENPC_ANAIDJAA, QFLAG_TALK);
		return;
	end
	if (TALKS[sequence] ~= nil) then
		for classId, _ in pairs(TALKS[sequence]) do
			quest:SetENpc(classId);
		end
	end
	if (sequence == SEQ_000 or sequence == SEQ_025) then
		quest:SetENpc(ENPC_ORCHARD, QFLAG_PUSH, false, true);
	elseif (sequence == SEQ_010) then
		quest:SetENpc(ENPC_WYBIR, QFLAG_TALK);
	elseif (sequence == SEQ_020) then
		quest:SetENpc(ENPC_WYBIR, QFLAG_TALK);
		for classId, _ in pairs(BRANCHES) do
			quest:SetENpc(classId, QFLAG_TALK);
		end
	elseif (sequence == SEQ_030) then
		quest:SetENpc(ENPC_ANAIDJAA, QFLAG_REWARD);
	end
end

local function warpTo(player, spot)
	GetWorldManager():DoZoneChange(player, spot[1], nil, 0, 15, spot[2], spot[3], spot[4], spot[5]);
end

local function heldBranch(player)
	local bag = player:GetItemPackage(INVENTORY_NORMAL);
	for classId, branch in pairs(BRANCHES) do
		if (bag:HasItem(branch.item)) then
			return classId, branch;
		end
	end
	return nil, nil;
end

local function heldBow(player)
	local bag = player:GetItemPackage(INVENTORY_NORMAL);
	for _, branch in pairs(BRANCHES) do
		if (bag:HasItem(branch.bow)) then
			return branch;
		end
	end
	return nil;
end

function onTalk(player, quest, npc, eventName)
	local npcClassId = npc.GetActorClassId();
	local seq = quest:GetSequence();
	local keyItems = player:GetItemPackage(INVENTORY_KEYITEMS);

	if (seq == SEQ_ACCEPT and npcClassId == ENPC_ANAIDJAA) then
		-- Join the guild, then the first task (1 = accepted).
		local accepted = callClientFunction(player, "delegateEvent", player, quest, "processEventANaidjaaStart");
		if (accepted == 1) then
			player:AcceptQuest(quest);
		end
		player:EndEvent();
		return;
	elseif (seq == SEQ_010 and npcClassId == ENPC_WYBIR) then
		-- wdk20020: the arrows delivered, and the cracked bow. It ends on an
		-- after-warp fade.
		callClientFunction(player, "delegateEvent", player, quest, "processEvent020");
		if (keyItems:HasItem(ITEM_VIBRANT_ARROWS)) then
			keyItems:RemoveItem(ITEM_VIBRANT_ARROWS, 1);
		else
			keyItems:RemoveItem(ITEM_ATRIUM_ARROW, 1);
		end
		keyItems:AddItem(ITEM_SPLINTERED_BOW, 1, 1);
		quest:StartSequence(SEQ_020);
		player:EndEvent();
		warpTo(player, WYBIR_SPOT);
		return;
	elseif (seq == SEQ_020 and BRANCHES[npcClassId] ~= nil) then
		-- Look at the branch, then take it or leave it. Only one at a time.
		local branch = BRANCHES[npcClassId];
		local bag = player:GetItemPackage(INVENTORY_NORMAL);
		-- Room first (#918): the held branch goes as this one comes, so its
		-- slot counts; a full bag changes nothing.
		if (not bag:HasItem(branch.item)) then
			local _, held = heldBranch(player);
			local takes = (held ~= nil) and {{held.item, 1}} or nil;
			if (not questBagHasRoom(player, {{branch.item, 1}}, takes)) then
				player:EndEvent();
				return;
			end
		end
		callClientFunction(player, "delegateEvent", player, quest, branch.look);
		local take = callClientFunction(player, "delegateEvent", player, quest, branch.ask);
		if (take == 1 and not bag:HasItem(branch.item)) then
			local _, held = heldBranch(player);
			if (held ~= nil) then
				bag:RemoveItem(held.item, 1);
			end
			bag:AddItem(branch.item, 1, 1);
		end
	elseif (seq == SEQ_020 and npcClassId == ENPC_WYBIR) then
		local branch = heldBow(player);
		local bag = player:GetItemPackage(INVENTORY_NORMAL);
		if (branch == nil) then
			-- No bow yet: where to look for timber.
			callClientFunction(player, "delegateEvent", player, quest, "processEvent020_2");
		elseif (branch.verdict ~= nil) then
			-- Too stiff, or too thin: try another branch.
			callClientFunction(player, "delegateEvent", player, quest, branch.verdict);
			bag:RemoveItem(branch.bow, 1);
		else
			-- The supple bow: just right. It ends on an after-warp fade.
			callClientFunction(player, "delegateEvent", player, quest, "processEvent025");
			bag:RemoveItem(branch.bow, 1);
			-- the new bow replaces the cracked one (saves from before #1004 hold none)
			if (keyItems:HasItem(ITEM_SPLINTERED_BOW)) then
				keyItems:RemoveItem(ITEM_SPLINTERED_BOW, 1);
			end
			quest:StartSequence(SEQ_025);
			player:EndEvent();
			warpTo(player, WYBIR_SPOT);
			return;
		end
	elseif (seq == SEQ_030 and npcClassId == ENPC_ANAIDJAA) then
		-- A'naidjaa knew all along; the guild's gift, and payment.
		callClientFunction(player, "delegateEvent", player, quest, "processEvent040");
		-- No reward window (#664): the 1.23b client has no reward rows for this quest.
		player:AddExp(REWARD_EXP, player.charaWork.parameterSave.state_mainSkill[0], 0);
		player:AddGil(REWARD_GIL);
		player:CompleteQuest(quest);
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
		-- wdk20010: the children, and their arrows for the Gods' Quiver. It
		-- ends on an after-warp fade.
		callClientFunction(player, "delegateEvent", player, quest, "processEvent010");
		player:GetItemPackage(INVENTORY_KEYITEMS):AddItem(ITEM_VIBRANT_ARROWS, 1, 1);
		quest:StartSequence(SEQ_010);
		player:EndEvent();
		warpTo(player, ORCHARD_SPOT);
		return;
	elseif (npcClassId == ENPC_ORCHARD and seq == SEQ_025) then
		-- wdk20030: the report, and Marcelloix, late.
		callClientFunction(player, "delegateEvent", player, quest, "processEvent030");
		quest:StartSequence(SEQ_030);
	end
	player:EndEvent();
end

-- The journal's Quest Items (#995): slots 1-3 the sturdy, supple and blooming
-- branches while in the bag; slot 4 the bow made from one (1 sturdy,
-- 2 supple, 3 blooming, 0 none).
function getJournalInformation(player, quest)
	local bag = player:GetItemPackage(INVENTORY_NORMAL);
	local function held(item) return bag:HasItem(item, 1) and 1 or 0; end
	local bow = 0;
	if (held(ITEM_STURDY_BOW) == 1) then
		bow = 1;
	elseif (held(ITEM_SUPPLE_BOW) == 1) then
		bow = 2;
	elseif (held(ITEM_BLOOMING_BOW) == 1) then
		bow = 3;
	end
	return held(ITEM_STURDY_BRANCH), held(ITEM_SUPPLE_BRANCH), held(ITEM_BLOOMING_BRANCH), bow, 0;
end

function getJournalMapMarkerList(player, quest)
	return MARKERS[quest:GetSequence()];
end
