require ("global")
require ("quest")
require ("questbattle")
require ("modifiers")

--[[

Quest Script

Name: 	Beckon of the Elementals
Code: 	Man2g0
Id: 	110008
Prereq: Whispers in the Wood (Man1g0 - 110007), Level 8

]]

-- Sequence Numbers
SEQ_000	= 0;  	-- Visit the ARC guild and speak to Nonolato.
SEQ_003	= 3;  	-- Echo instance just before fight.
SEQ_004	= 4;  	-- Battle elemental duty (content SimpleContentMan2g001); a KO
				-- comes back here, in the echo with O-App-Pesi.
SEQ_005	= 5;  	-- Return to CRP guild.
SEQ_010	= 10;  	-- Talk to Miounne on the LS.
SEQ_015	= 15;	-- Go to CNJ guild.
SEQ_020	= 20;	-- Enter the CNJ guild in echo.
SEQ_025	= 25;	-- Talk to Fye in CNJ echo.
SEQ_030	= 30;	-- Talk to O-App-Pesi in CNJ echo.
SEQ_035	= 35;	-- Head to Mih Khetto Amphitheatre
SEQ_040	= 40;	-- Amphitheatre echo, talk to Fye.
SEQ_045	= 45;	-- Weird ass echo with Yda/Papalymo.
SEQ_050	= 50;	-- Unused? Khrimm burning the tree.
SEQ_055	= 55;	-- Unused? Meteorshower and collapsing.
SEQ_060	= 60;	-- Unused? Post quest text.

-- Actor Class Ids
MIOUNNE 					= 1000230;

-- ARC Guild/Battle/Post Battle
NONOLATO					= 1000463;
ANAIDJAA					= 1000465;

-- Outside CNJ Guild
WISE_LOOKING_CONJURER		= 1000743;
DISQUIETED_LANCER			= 1000744;
ENTHUSIASTIC_ARCHER			= 1000745;
EMBITTERED_ARCHER			= 1000746;
DISCONCERTED_CONJURER		= 1000747;
-- No source names the Fane door trigger or the Lichenweed echo exit, so
-- they borrow two stripped trigger classes (seed/114). Seq 015's journal
-- marker is on Soileine: she starts the echo, not a trigger.
OUTSIDE_ECHO_TRIGGER		= 1090280;
CNJ_BRIDGE_TRIGGER			= 1090200;

-- CNJ Guild
FYE							= 1000014;
O_APP_PESI					= 1000033;
SOILEINE					= 1000234;
SOILEINE_ECHO_SPAWN			= "man2g0_10_soileine";	-- her spawn inside the Fane echo
SILKY_HAIRED_CONJURER		= 1000748;
ENIGMATIC_CONJURER			= 1000749;

-- Amphitheatre
YDA							= 1000009;
PAPALYMO					= 1000010;
TKEBBE						= 1000015;
NGOLBB						= 1000016;
FARRIMOND					= 1000017;
BURCHARD					= 1000018;
URSBAEN						= 1000022;
HANDELOUP					= 1000023;
GRINNAUX					= 1000024;
FUFUCHA						= 1000237;
WISPILY_WHISKERED_WOODWORKER = 1000562;
NIALL						= 1000754;
RESPECTABLE_ROEGADYN		= 1000755;
AGING_ELEZEN				= 1000756;
URBANE_ELEZEN				= 1000757;
SUGARSTRUNG_SCHOOLGIRL		= 1000824;
UNDERPRIVILEGED_URCHIN		= 1000825;
SQUEALING_SPRAT				= 1000826;
DESERTED_DAUGHTER			= 1000827;
TROUBLESOME_TOMBOY			= 1000828;
OVERANIMATED_HYUR			= 1001485;
GOOD_NATURED_GOODWIFE		= 1001486;
FASTIDIOUS_FELLOW			= 1001487;
MERRY_OLD_MATRON			= 1001488;
WELL_GROOMED_WOMAN			= 1001489;

AMPHITHEATRE_TRIGGER		= 1090279;
FST_ECHO_TRIGGER			= 1090281;

-- Where the quest moves the player (zone, private area type, x, y, z, rotation)
ARC_ECHO			= {206, 0, 232.6, 12.0, -1271.7, 2.6};		-- Quiver's Hold, before the ranging
ARC_GUILD			= {206, nil, 232.6, 12.0, -1271.7, 2.6};
-- On the Fane's front path between Soileine and the door. The old spot,
-- (-320.3, 7.5, -1700.8), had no floor at y 7.5 (only a ledge at 27):
-- players fell under the world there, both into and out of the echo (#453).
CNJ_ECHO			= {206, 10, -345.0, 6.8, -1700.5, -1.48};
CNJ_GUILD			= {206, nil, -345.0, 6.8, -1700.5, -1.48};

-- The Spirit of the Wood battle, East Shroud by Camp Nine Ivies (spots
-- walked on the client's collision floor: tools/terrain). Battle npcs:
-- 3462 the spirit, 3463-3465 Grinnaux, Handeloup, T'kebbe.
SPIRIT_FIGHT_SPOT	= {151, 1690.0, 20.49, -878.0, 2.6};
MAN2G0_FIGHT = {
	allies = { 3463, 3464, 3465 },
	waves = { { 3462 } },
	limitSeconds = 20 * 60,
	foesOnAllies = true,
	winSignal = "allyFightWon",
};

-- The spirit's aspect and O-App-Pesi's wards (the user's rules, 2026-11-13;
-- the 1.0 duty from Gamer Escape's walkthrough). Every 30 seconds the
-- spirit takes a new element, and its moves and swings deal that element.
-- O-App-Pesi stands in the duty: talk to him and pick the element to ward
-- against (his menu: wind, earth, water), and the ward goes on you and the
-- three allies. A ward blocks its element until it has absorbed WARD_POOL
-- damage, then it is destroyed. In 1.0 you cast the ward on each NPC by
-- hand; here it lands on everyone at once. The pool size is our choice
-- (no 1.0 number found).
O_APP_PESI_DUTY_SPOT	= {1684.0, 20.69, -882.0, 2.6};	-- behind the player's start, away from the spirit
MAN2G0_ASPECTS			= { 7, 8, 10 };		-- ActionProperty wind, earth, water, in the menu's order
MAN2G0_ASPECT_NAMES		= { "wind", "earth", "water" };
MAN2G0_WARDS			= { modifiersGlobal.WindWard, modifiersGlobal.EarthWard, modifiersGlobal.WaterWard };
ASPECT_CHANGE_SECONDS	= 30;
WARD_POOL				= 300;
-- Quest counters: the talk (quest Lua) records the pick, the duty's tick
-- (content Lua, a separate Lua state) puts the ward on.
COUNTER_WARD_ELEMENT	= 0;	-- 1-3, an index into MAN2G0_ASPECTS
COUNTER_WARD_CASTS		= 1;	-- wards asked for in this try

-- Msg packs for the Npc LS
NPCLS_MSGS = {
	{65, 66, 67}, 			-- SEQ_010
	{112, 113, 114, 115}, 	-- SEQ_070
};

-- Quest Markers
MRKR_STEP1				= 11000801;
MRKR_STEP2				= 11000802;
MRKR_STEP3				= 11000803;
MRKR_STEP4				= 11000804;
MRKR_STEP5				= 11000805;
MRKR_STEP6				= 11000806;
MRKR_STEP7				= 11000807;
MRKR_STEP8				= 11000808;
MRKR_STEP9				= 11000809;
MRKR_STEP10				= 11000810;
MRKR_STEP11				= 11000811;
MRKR_STEP12				= 11000812;

function onStart(player, quest)	
	quest:StartSequence(SEQ_000);
end

function onFinish(player, quest)
end

function onStateChange(player, quest, sequence)
	local data = quest:GetData();
	if (sequence == SEQ_ACCEPT) then
		quest:SetENpc(MIOUNNE, QFLAG_TALK);
	elseif (sequence == SEQ_000) then
		quest:SetENpc(NONOLATO, QFLAG_TALK);
		quest:SetENpc(MIOUNNE);
	elseif (sequence == SEQ_003 or sequence == SEQ_004) then
		quest:SetENpc(O_APP_PESI, QFLAG_TALK);
		quest:SetENpc(NONOLATO);
	elseif (sequence == SEQ_005) then
		quest:SetENpc(ANAIDJAA, QFLAG_TALK);
	elseif (sequence == SEQ_015) then
		quest:SetENpc(SOILEINE, QFLAG_TALK);
		quest:SetENpc(MIOUNNE);
	elseif (sequence == SEQ_020) then
		quest:SetENpc(OUTSIDE_ECHO_TRIGGER, QFLAG_PUSH, false, true);
		quest:SetENpc(CNJ_BRIDGE_TRIGGER);
		quest:SetENpc(WISE_LOOKING_CONJURER);
		quest:SetENpc(DISQUIETED_LANCER);
		quest:SetENpc(ENTHUSIASTIC_ARCHER);
		quest:SetENpc(EMBITTERED_ARCHER);
		quest:SetENpc(DISCONCERTED_CONJURER);
		quest:SetENpc(SILKY_HAIRED_CONJURER);
		quest:SetENpc(SOILEINE);
		quest:SetENpc(ENIGMATIC_CONJURER);
	elseif (sequence == SEQ_025) then
		quest:SetENpc(FYE, QFLAG_TALK);
		quest:SetENpc(O_APP_PESI);
		quest:SetENpc(SOILEINE);
		quest:SetENpc(ENIGMATIC_CONJURER);
		quest:SetENpc(SILKY_HAIRED_CONJURER);
		quest:SetENpc(DISCONCERTED_CONJURER);
	elseif (sequence == SEQ_030) then
		quest:SetENpc(O_APP_PESI, QFLAG_TALK);
		quest:SetENpc(FYE);
		quest:SetENpc(SOILEINE);
		quest:SetENpc(ENIGMATIC_CONJURER);
		quest:SetENpc(SILKY_HAIRED_CONJURER);
		quest:SetENpc(DISCONCERTED_CONJURER);
	elseif (sequence == SEQ_035) then
		quest:SetENpc(AMPHITHEATRE_TRIGGER, QFLAG_PUSH, false, true);
	elseif (sequence == SEQ_040) then
		quest:SetENpc(FYE, QFLAG_TALK);
		quest:SetENpc(YDA);
		quest:SetENpc(PAPALYMO);
		quest:SetENpc(TKEBBE);
		quest:SetENpc(NGOLBB);
		quest:SetENpc(FARRIMOND);
		quest:SetENpc(BURCHARD);
		quest:SetENpc(URSBAEN);
		quest:SetENpc(HANDELOUP);
		quest:SetENpc(GRINNAUX);
		quest:SetENpc(FUFUCHA);
		quest:SetENpc(WISPILY_WHISKERED_WOODWORKER);
		quest:SetENpc(NIALL);
		quest:SetENpc(RESPECTABLE_ROEGADYN);
		quest:SetENpc(AGING_ELEZEN);
		quest:SetENpc(URBANE_ELEZEN);
		quest:SetENpc(SUGARSTRUNG_SCHOOLGIRL);
		quest:SetENpc(UNDERPRIVILEGED_URCHIN);
		quest:SetENpc(SQUEALING_SPRAT);
		quest:SetENpc(DESERTED_DAUGHTER);
		quest:SetENpc(TROUBLESOME_TOMBOY);
		quest:SetENpc(OVERANIMATED_HYUR);
		quest:SetENpc(GOOD_NATURED_GOODWIFE);
		quest:SetENpc(FASTIDIOUS_FELLOW);
		quest:SetENpc(MERRY_OLD_MATRON);
		quest:SetENpc(WELL_GROOMED_WOMAN);
	elseif (sequence == SEQ_045) then
		quest:SetENpc(FST_ECHO_TRIGGER, QFLAG_PUSH, false, true);
		quest:SetENpc(YDA);
		quest:SetENpc(PAPALYMO);
	elseif (sequence == SEQ_050) then
		quest:SetENpc(MIOUNNE, QFLAG_REWARD);
	end	
end

function onTalk(player, quest, npc)
	local sequence = quest:getSequence();
	local classId = npc:GetActorClassId();

	if (sequence == SEQ_ACCEPT) then
		if (classId == MIOUNNE) then
			callClientFunction(player, "delegateEvent", player, quest, "processEventMiounneStart");
			player:EndEvent();
			player:AcceptQuest(quest, true);
			return;
		end
	elseif (sequence == SEQ_000) then
		if (classId == NONOLATO) then
			callClientFunction(player, "delegateEvent", player, quest, "processEvent007");
			quest:StartSequence(SEQ_003);
			player:EndEvent();
			quest:UpdateENPCs();
			warpTo(player, ARC_ECHO);
			return;
		elseif (classId == MIOUNNE) then
			callClientFunction(player, "delegateEvent", player, quest, "processEvent005_2");
		end
	elseif (sequence == SEQ_003 or sequence == SEQ_004) then
		if (classId == O_APP_PESI and sequence == SEQ_004 and player:GetZoneID() == SPIRIT_FIGHT_SPOT[1]) then
			-- In the duty: a ward.
			attuneWard(player, quest);
			return;
		elseif (classId == O_APP_PESI) then
			-- The first ask, then the shorter one on a retry.
			local ask = (sequence == SEQ_003) and "processEvent007_2" or "processEvent007_2_2";
			if (callClientFunction(player, "delegateEvent", player, quest, ask) == 1) then
				startDuty(player, quest);
			else
				player:EndEvent();
			end
			return;
		elseif (classId == NONOLATO) then
			callClientFunction(player, "delegateEvent", player, quest, "processEvent007_3");
		end
	elseif (sequence == SEQ_005) then
		if (classId == ANAIDJAA) then
			callClientFunction(player, "delegateEvent", player, quest, "processEvent020");
			quest:NewNpcLsMsg(1);
			quest:StartSequence(SEQ_010);
		end
	elseif (sequence == SEQ_015) then
		if (classId == SOILEINE) then
			callClientFunction(player, "delegateEvent", player, quest, "processEvent030");
			quest:StartSequence(SEQ_020);
			player:EndEvent();
			warpTo(player, CNJ_ECHO);
			return;
		elseif (classId == MIOUNNE) then
			callClientFunction(player, "delegateEvent", player, quest, "processEvent020_2");
		--elseif (classId == ZEZEKUTA) then
		--	callClientFunction(player, "delegateEvent", player, quest, "processEvent020_3");
		end
	elseif ((sequence == SEQ_020 or sequence == SEQ_025 or sequence == SEQ_030)
			and classId == SOILEINE and npc:GetUniqueId() ~= SOILEINE_ECHO_SPAWN) then
		-- Outside the echo (after a Return or a logout) she sends the
		-- player back in; the door trigger and Fye only spawn inside (#453).
		callClientFunction(player, "delegateEvent", player, quest, "processEvent030");
		player:EndEvent();
		warpTo(player, CNJ_ECHO);
		return;
	elseif (sequence == SEQ_020) then
		if (classId == SOILEINE) then
			callClientFunction(player, "delegateEvent", player, quest, "processEvent030_2");
		elseif (classId == DISQUIETED_LANCER) then
			callClientFunction(player, "delegateEvent", player, quest, "processEvent030_3");
		elseif (classId == DISCONCERTED_CONJURER) then
			callClientFunction(player, "delegateEvent", player, quest, "processEvent030_4");
		elseif (classId == WISE_LOOKING_CONJURER) then
			callClientFunction(player, "delegateEvent", player, quest, "processEvent030_5");
		elseif (classId == ENIGMATIC_CONJURER) then
			callClientFunction(player, "delegateEvent", player, quest, "processEvent030_6");
		elseif (classId == SILKY_HAIRED_CONJURER) then
			callClientFunction(player, "delegateEvent", player, quest, "processEvent030_7");
		elseif (classId == ENTHUSIASTIC_ARCHER) then
			callClientFunction(player, "delegateEvent", player, quest, "processEvent030_8");
		elseif (classId == EMBITTERED_ARCHER) then
			callClientFunction(player, "delegateEvent", player, quest, "processEvent030_9");
		end
	elseif (sequence == SEQ_025) then
		if (classId == FYE) then
			callClientFunction(player, "delegateEvent", player, quest, "processEvent045");
			quest:StartSequence(SEQ_030);
		elseif (classId == SILKY_HAIRED_CONJURER) then
			callClientFunction(player, "delegateEvent", player, quest, "processEvent040_2");
		elseif (classId == DISCONCERTED_CONJURER) then
			callClientFunction(player, "delegateEvent", player, quest, "processEvent040_3");
		elseif (classId == SOILEINE) then
			callClientFunction(player, "delegateEvent", player, quest, "processEvent040_4");
		elseif (classId == O_APP_PESI) then
			callClientFunction(player, "delegateEvent", player, quest, "processEvent040_5");
		elseif (classId == ENIGMATIC_CONJURER) then
			callClientFunction(player, "delegateEvent", player, quest, "processEvent040_6");
		end
	elseif (sequence == SEQ_030) then
		if (classId == O_APP_PESI) then
			callClientFunction(player, "delegateEvent", player, quest, "processEvent050");
			quest:StartSequence(SEQ_035);
			player:EndEvent();
			warpTo(player, CNJ_GUILD);
			return;
		elseif (classId == FYE) then
			callClientFunction(player, "delegateEvent", player, quest, "processEvent045_2");
		elseif (classId == SILKY_HAIRED_CONJURER) then
			callClientFunction(player, "delegateEvent", player, quest, "processEvent040_2");
		elseif (classId == DISCONCERTED_CONJURER) then
			callClientFunction(player, "delegateEvent", player, quest, "processEvent040_3");
		elseif (classId == SOILEINE) then
			callClientFunction(player, "delegateEvent", player, quest, "processEvent040_4");
		elseif (classId == ENIGMATIC_CONJURER) then
			callClientFunction(player, "delegateEvent", player, quest, "processEvent040_6");
		end
	elseif (sequence == SEQ_035) then
		if (classId == MIOUNNE) then
			callClientFunction(player, "delegateEvent", player, quest, "processEvent050_2");
		end
	elseif (sequence == SEQ_040) then
		if (classId == FYE) then
			callClientFunction(player, "delegateEvent", player, quest, "processEvent070");
			quest:StartSequence(SEQ_045);
			player:EndEvent();
			quest:UpdateENPCs();
			GetWorldManager():DoZoneChange(player, 153, "PrivateAreaMasterPast", 0, 0, -1947.013, 0.063, -893.221, -1.9);
			return;
		elseif (classId == NIALL) then
			callClientFunction(player, "delegateEvent", player, quest, "processEvent060_2");
		elseif (classId == YDA) then
			callClientFunction(player, "delegateEvent", player, quest, "processEvent060_3");
		elseif (classId == PAPALYMO) then
			callClientFunction(player, "delegateEvent", player, quest, "processEvent060_4");
		elseif (classId == FUFUCHA) then
			callClientFunction(player, "delegateEvent", player, quest, "processEvent060_5");
		elseif (classId == BURCHARD) then
			callClientFunction(player, "delegateEvent", player, quest, "processEvent060_6");
		elseif (classId == URSBAEN) then
			callClientFunction(player, "delegateEvent", player, quest, "processEvent060_7");
		elseif (classId == NGOLBB) then
			callClientFunction(player, "delegateEvent", player, quest, "processEvent060_8");
		elseif (classId == FARRIMOND) then
			callClientFunction(player, "delegateEvent", player, quest, "processEvent060_9");
		elseif (classId == TKEBBE) then
			callClientFunction(player, "delegateEvent", player, quest, "processEvent060_10");
		elseif (classId == HANDELOUP) then
			callClientFunction(player, "delegateEvent", player, quest, "processEvent060_11");
		elseif (classId == GRINNAUX) then
			callClientFunction(player, "delegateEvent", player, quest, "processEvent060_12");
		elseif (classId == SQUEALING_SPRAT) then
			callClientFunction(player, "delegateEvent", player, quest, "processEvent060_13");
		elseif (classId == UNDERPRIVILEGED_URCHIN) then
			callClientFunction(player, "delegateEvent", player, quest, "processEvent060_14");
		elseif (classId == SUGARSTRUNG_SCHOOLGIRL) then
			callClientFunction(player, "delegateEvent", player, quest, "processEvent060_15");
		elseif (classId == DESERTED_DAUGHTER) then
			callClientFunction(player, "delegateEvent", player, quest, "processEvent060_16");
		elseif (classId == TROUBLESOME_TOMBOY) then
			callClientFunction(player, "delegateEvent", player, quest, "processEvent060_17");
		elseif (classId == AGING_ELEZEN) then
			callClientFunction(player, "delegateEvent", player, quest, "processEvent060_18");
		elseif (classId == WISPILY_WHISKERED_WOODWORKER) then
			callClientFunction(player, "delegateEvent", player, quest, "processEvent060_19");
		elseif (classId == RESPECTABLE_ROEGADYN) then
			callClientFunction(player, "delegateEvent", player, quest, "processEvent060_20");
		elseif (classId == URBANE_ELEZEN) then
			callClientFunction(player, "delegateEvent", player, quest, "processEvent060_21");
		elseif (classId == MERRY_OLD_MATRON) then
			callClientFunction(player, "delegateEvent", player, quest, "processEvent060_22");
		elseif (classId == WELL_GROOMED_WOMAN) then
			callClientFunction(player, "delegateEvent", player, quest, "processEvent060_23");
		elseif (classId == GOOD_NATURED_GOODWIFE) then
			callClientFunction(player, "delegateEvent", player, quest, "processEvent060_24");
		elseif (classId == OVERANIMATED_HYUR) then
			callClientFunction(player, "delegateEvent", player, quest, "processEvent060_25");
		elseif (classId == FASTIDIOUS_FELLOW) then
			callClientFunction(player, "delegateEvent", player, quest, "processEvent060_26");
		end
	elseif (sequence == SEQ_050) then
		if (classId == MIOUNNE) then
			callClientFunction(player, "delegateEvent", player, quest, "processEvent080_01", 1);
			callClientFunction(player, "delegateEvent", player, quest, "sqrwa", 500, 1, 1, 2);
			-- Completion reward from the client's quest reward sheet: 500 EXP + 30,000 gil.
			player:AddExp(500, player.charaWork.parameterSave.state_mainSkill[0], 0);
			player:AddGil(30000);
			player:EndEvent();
			player:CompleteQuest(quest);
			return;
		end
	elseif (sequence == SEQ_045) then
		if (classId == YDA) then
			callClientFunction(player, "delegateEvent", player, quest, "processEvent070_2");
		elseif (classId == PAPALYMO) then
			callClientFunction(player, "delegateEvent", player, quest, "processEvent070_3");
		end
	end
	
	player:EndEvent();
	quest:UpdateENPCs();
end

function onPush(player, quest, npc)
	local data = quest:GetData();
	local sequence = quest:getSequence();
	local classId = npc:GetActorClassId();
	
	if (sequence == SEQ_020) then
		if (classId == OUTSIDE_ECHO_TRIGGER) then
			-- The scene fades to a loading screen and waits for a zone change
			callClientFunction(player, "delegateEvent", player, quest, "processEvent040");
			quest:StartSequence(SEQ_025);
			player:EndEvent();
			warpTo(player, CNJ_ECHO);
			return;
		end
	elseif (sequence == SEQ_035) then
		if (classId == AMPHITHEATRE_TRIGGER) then
			callClientFunction(player, "delegateEvent", player, quest, "processEvent060");
			quest:StartSequence(SEQ_040);
			player:EndEvent();
			quest:UpdateENPCs();
			GetWorldManager():DoZoneChange(player, 206, "PrivateAreaMasterPast", 12, 0, -96.875, 10.586, -1630.849, -3.101);
			return;
		end
	elseif (sequence == SEQ_045) then
		if (classId == FST_ECHO_TRIGGER) then
			callClientFunction(player, "delegateEvent", player, quest, "processEvent080");
			quest:StartSequence(SEQ_050);
			player:EndEvent();
			-- Back at the Adventurers' Guild, Miounne takes the quest. (A
			-- notice event can't carry it: the reward box never answers one.)
			GetWorldManager():DoZoneChange(player, 155, nil, 0, 15, 60.225, 4.0, -1218.445, 0.862);
			return;
		end
	end
	
	player:EndEvent();
	quest:UpdateENPCs();
end

function onNotice(player, quest, target)
	player:EndEvent();
end

function onNpcLS(player, quest, from, msgStep)
	local sequence = quest:getSequence();
	local msgPack;

	if (from == 1) then
		-- The latest call made by this step: one can be opened late.
		if (sequence >= SEQ_010) then
			msgPack = 1;
		end
		local line = nextNpcLsLine(quest, NPCLS_MSGS, msgPack, msgStep);
		if (line == nil) then
			player:EndEvent();
			return;
		end

		-- Quick way to handle all msgs nicely.
		player:SendGameMessageLocalizedDisplayName(quest, line, MESSAGE_TYPE_NPC_LINKSHELL, 1300018); -- Miounne
		if (msgStep >= #NPCLS_MSGS[msgPack]) then
			quest:EndOfNpcLsMsgs();
		else
			quest:ReadNpcLsMsg();
		end
		
		-- Handle anything else
		if (sequence == SEQ_010) then
			quest:StartSequenceForNpcLs(SEQ_015);
		end
	end
	
	player:EndEvent();
end

function getJournalMapMarkerList(player, quest)
	local sequence = quest:getSequence();
	
	if (sequence == SEQ_000) then
		return MRKR_STEP1;
	elseif (sequence == SEQ_003 or sequence == SEQ_004) then
		return MRKR_STEP2;
	elseif (sequence == SEQ_005) then
		return MRKR_STEP3;
	elseif (sequence == SEQ_015) then
		return MRKR_STEP4;
	elseif (sequence == SEQ_020) then
		return MRKR_STEP5;
	elseif (sequence == SEQ_025) then
		return MRKR_STEP6;
	elseif (sequence == SEQ_030) then
		return MRKR_STEP7;
	elseif (sequence == SEQ_035) then
		return MRKR_STEP8;
	elseif (sequence == SEQ_040) then
		return MRKR_STEP9;
	elseif (sequence == SEQ_045) then
		return MRKR_STEP10;
	end	
end

-- O-App-Pesi's battle against the Spirit of the Wood (content
-- SimpleContentMan2g001, director QuestDirectorMan2g001).
function startDuty(player, quest)
	quest:StartSequence(SEQ_004);
	local data = quest:GetData();
	data:SetCounter(COUNTER_WARD_ELEMENT, 0);
	data:SetCounter(COUNTER_WARD_CASTS, 0);
	questBattle.start(player, "Man2g001", SPIRIT_FIGHT_SPOT, "Quest/QuestDirectorMan2g001");
end

-- The spirit is down: back to the guild (the director calls this).
function finishMan2g0Fight(player, quest)
	quest:StartSequence(SEQ_005);
	player:EndEvent();
	player:SetMod(modifiersGlobal.MinimumHpLock, 0);
	clearWards(player);
	player:GetZone():ContentFinished();
	warpTo(player, ARC_GUILD);
end

-- O-App-Pesi in the duty: "Which element do you wish to ward against?"
-- (processEventTrial001: 1 the first time, 2 after; it returns the pick),
-- then he attunes it (processEventTrial002). The duty's tick puts it on.
function attuneWard(player, quest)
	local data = quest:GetData();
	local casts = data:GetCounter(COUNTER_WARD_CASTS);
	local pick = callClientFunction(player, "delegateEvent", player, quest, "processEventTrial001", casts == 0 and 1 or 2);
	if (MAN2G0_ASPECTS[pick] ~= nil) then
		callClientFunction(player, "delegateEvent", player, quest, "processEventTrial002");
		data:SetCounter(COUNTER_WARD_ELEMENT, pick);
		data:SetCounter(COUNTER_WARD_CASTS, casts + 1);
	end
	player:EndEvent();
end

-- No ward outlasts the duty.
function clearWards(player)
	for _, ward in ipairs(MAN2G0_WARDS) do
		player:SetMod(ward, 0);
	end
end

-- A KO (or time up): you come to outside Quiver's Hold, and Nonolato puts
-- you back in the echo with O-App-Pesi to try again (the content calls this).
function loseMan2g0Fight(player, area, why)
	clearWards(player);
	area:ContentFinished();
	warpTo(player, ARC_ECHO);
end

function warpTo(player, spot)
	GetWorldManager():DoZoneChange(player, spot[1], spot[2] and "PrivateAreaMasterPast" or nil, spot[2] or 0, 15, spot[3], spot[4], spot[5], spot[6]);
end