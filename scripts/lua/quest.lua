--[[

Special constants used by quest scripts.

]]

-- QUEST FLAGS
QFLAG_OFF		= 0;
QFLAG_OFF_HIDE	= 1;
QFLAG_TALK		= 2;
QFLAG_PUSH		= 3;
QFLAG_REWARD	= 4;
QFLAG_MAPONLY	= 5;
-- 15 ported quest scripts (man0u0, man0l0, etc1l8, ...) gate their
-- markers with `data:GetFlag(...) and QFLAG_NONE or QFLAG_TALK`.
-- Upstream Meteor never defines QFLAG_NONE, so it evaluates to nil and
-- the Lua `and nil or X` trap makes the expression ALWAYS yield X —
-- markers never clear and (in man0u0's case) the SEQ_000 tutorial looks
-- stuck (Garlemald-Server #26). Defining it as 0 (truthy in Lua, equal
-- to QFLAG_OFF on the wire) makes those expressions behave as written.
QFLAG_NONE		= 0;

-- SPECIAL SEQUENCE CONSTANTS
SEQ_ACCEPT		= 65535;
SEQ_COMPLETE	= 65534;

-- NPC LS
NPCLS_GONE		= 0;
NPCLS_INACTIVE	= 1;
NPCLS_ACTIVE	= 2;
NPCLS_ALERT		= 3;
-- The three innkeepers' desk menu (take a room / set the inn as homepoint), as their own scripts run
-- it. A quest that claims an innkeeper (the Hildibrand offers do) calls this after its own line, or
-- the inn room the quest starts in could not be reached.
INN_DESKS = {
	[1000167] = { dft = "DftSea", func = "defaultTalkWithInn_Desk",   inn = 1, x = -160.048, z = -165.737, place = 1070 }, -- Mytesyn, the Mizzenmast
	[1000458] = { dft = "DftFst", func = "defaultTalkWithInn_Desk",   inn = 2, x = 160.048,  z = 154.263,  place = 2075 }, -- V'korolon, the Roost
	[1002047] = { dft = "DftWil", func = "defaultTalkWithInn_Desk_2", inn = 3, x = 0.048,    z = -5.737,   place = 3071 }, -- Kopuru Fupuru, the Hourglass
};

function innDeskTalk(player, classId)
	local desk = INN_DESKS[classId];
	if (desk == nil) then
		return;
	end
	local choice = callClientFunction(player, "delegateEvent", player, GetStaticActor(desk.dft), desk.func, nil, nil, nil);
	if (choice == 1) then
		GetWorldManager():DoZoneChange(player, 244, nil, 0, 15, desk.x, 0, desk.z, 0);
	elseif (choice == 2) then
		if (player:GetHomePointInn() ~= desk.inn) then
			player:SetHomePointInn(desk.inn);
			player:SendGameMessage(GetWorldMaster(), 60019, 0x20, desk.place); -- Secondary homepoint set to <inn>
		else
			player:SendGameMessage(GetWorldMaster(), 51140, 0x20); -- This inn is already your Secondary Homepoint
		end
	end
end

-- The text id of an NPC linkpearl call's next line. `packs` holds each call's
-- lines and `msgPack` says which call. A player can open a call long after it
-- came: with no line left to say, the call ends here (so the pearl stops
-- glowing) and this returns nil; the caller then only closes the event.
function nextNpcLsLine(quest, packs, msgPack, msgStep)
	local pack = msgPack and packs[msgPack];
	local line = pack and pack[msgStep];
	if (line == nil) then
		quest:EndOfNpcLsMsgs();
	end
	return line;
end

-- The story items each quest gives, as { catalog id, the most it gives } (#980).
-- A quest dropped before it is done takes them back: returnQuestItems, from its
-- onFinish. content-test --abandon-gate fails on a quest that leaves one behind.
QUEST_STORY_ITEMS = {
	[110016] = { { 11000096, 1 } }, -- Man304
	[110102] = { { 11000132, 1 } }, -- Exc306
	[110262] = { { 11000101, 1 } }, -- Cnj306
	[110300] = { { 11000026, 1 }, { 11000061, 1 }, { 11000067, 1 } }, -- Wdk200
	[110301] = { { 11000029, 1 } }, -- Wdk300
	[110321] = { { 11000022, 1 } }, -- Bsm300
	[110322] = { { 11000052, 1 } }, -- Bsm306
	[110360] = { { 11000110, 1 }, { 11000111, 1 }, { 11000112, 1 }, { 11000113, 1 }, { 11000121, 1 } }, -- Gld200
	[110361] = { { 11000114, 1 }, { 11000122, 1 }, { 11000123, 1 }, { 11000124, 1 } }, -- Gld300
	[110362] = { { 11000117, 1 }, { 11000118, 1 }, { 11000119, 1 } }, -- Gld306
	[110380] = { { 11000044, 1 }, { 11000046, 1 } }, -- Tan200
	[110381] = { { 11000021, 1 } }, -- Tan300
	[110382] = { { 11000048, 1 } }, -- Tan306
	[110400] = { { 11000055, 1 } }, -- Wvr200
	[110401] = { { 11000139, 1 } }, -- Wvr300
	[110420] = { { 11000076, 1 } }, -- Alc200
	[110421] = { { 11000041, 1 } }, -- Alc300
	[110422] = { { 11000078, 1 } }, -- Alc306
	[110442] = { { 11000072, 2 }, { 11000074, 1 }, { 11000075, 1 } }, -- Cul306
	[110481] = { { 11000085, 1 } }, -- Hrv300
	[110482] = { { 11000123, 1 } }, -- Hrv306
	[110501] = { { 11000025, 1 } }, -- Fsh300
	[110627] = { { 11000351, 1 } }, -- Sum6a0
	[110642] = { { 11000174, 1 } }, -- Etc1l9
	[110646] = { { 11000228, 1 } }, -- Etc2l3
	[110648] = { { 11000227, 1 }, { 11000206, 1 } }, -- Etc2l5
	[110654] = { { 11000140, 1 } }, -- Etc1g0
	[110655] = { { 11000141, 1 } }, -- Etc1g1
	[110668] = { { 11000202, 2 } }, -- Etc2g4
	[110669] = { { 11000221, 2 } }, -- Etc2g5
	[110682] = { { 11000165, 2 } }, -- Etc1u7
	[110683] = { { 11000166, 2 } }, -- Etc1u8
	[110690] = { { 11000219, 2 } }, -- Etc2u5
	[110695] = { { 11000167, 1 }, { 11000168, 1 }, { 11000169, 1 }, { 11000170, 1 }, { 11000171, 1 } }, -- Etc3u0
	[110726] = { { 11000172, 1 } }, -- Etc3u1
	[110728] = { { 11000209, 1 } }, -- Etc3u3
	[110736] = { { 11000204, 1 } }, -- Etc3g2
	[110737] = { { 11000208, 1 } }, -- Etc3g3
	[110744] = { { 11000175, 1 } }, -- Etc3l1
	[110745] = { { 11000203, 2 } }, -- Etc3l2
	[110772] = { { 11000176, 1 } }, -- Wld0l2
	[110774] = { { 11000304, 1 } }, -- Wld0l4
	[110811] = { { 11000210, 1 } }, -- Etc101
	[110818] = { { 11000222, 1 } }, -- Etc200
	[110819] = { { 11000225, 1 } }, -- Etc201
	[110828] = { { 11000224, 1 } }, -- Etc5g0
	[110838] = { { 11000223, 1 } }, -- Etc5l0
	[110867] = { { 11000352, 1 } }, -- Sum6g0
	[111222] = { { 11000552, 1 } }, -- Mnk0j2
	[111223] = { { 11000553, 1 } }, -- Mnk0j3
	[111224] = { { 11000555, 1 } }, -- Mnk0j4
	[111241] = { { 11000551, 1 } }, -- Whm0j1
	[111261] = { { 11000556, 1 } }, -- Blm0j1
	[111281] = { { 11000558, 1 } }, -- Pld0j1
	[111301] = { { 11000557, 1 } }, -- Brd0j1
	[111401] = { { 11000254, 1 } }, -- Com0l1
	[111404] = { { 11000259, 1 } }, -- Com0l4
	[111410] = { { 11000263, 1 }, { 11000267, 1 }, { 11000268, 1 } }, -- Com5l0
	[111411] = { { 11000269, 1 }, { 11000270, 1 } }, -- Com5l1
	[111416] = { { 11000413, 1 }, { 11000414, 1 }, { 11000415, 1 }, { 11000416, 1 }, { 11000417, 1 }, { 11000418, 1 }, { 11000419, 1 }, { 11000420, 1 } }, -- Gcl101
	[111420] = { { 11000408, 1 } }, -- Gcl304
	[111427] = { { 11000423, 1 }, { 11000421, 1 } }, -- Gcl102 (11000421: saves before #1013)
	[111430] = { { 11000431, 1 }, { 11000432, 1 } }, -- Gcl104
	[111431] = { { 11000433, 1 }, { 11000434, 1 }, { 11000435, 1 }, { 11000436, 1 }, { 11000437, 1 } }, -- Gcl105
	[111601] = { { 11000251, 1 } }, -- Com0g1
	[111604] = { { 11000257, 1 }, { 11000258, 1 } }, -- Com0g4
	[111605] = { { 11000271, 1 }, { 11000272, 1 } }, -- Com0g5
	[111610] = { { 11000260, 1 } }, -- Com5g0
	[111611] = { { 11000264, 1 } }, -- Com5g1
	[111616] = { { 11000413, 1 }, { 11000414, 1 }, { 11000415, 1 }, { 11000416, 1 }, { 11000417, 1 }, { 11000418, 1 }, { 11000419, 1 }, { 11000420, 1 } }, -- Gcg101
	[111617] = { { 11000402, 1 }, { 11000401, 1 } }, -- Gcg301
	[111618] = { { 11000403, 1 } }, -- Gcg302
	[111620] = { { 11000409, 1 }, { 11000410, 1 }, { 11000411, 1 } }, -- Gcg304
	[111627] = { { 11000422, 2 } }, -- Gcg102
	[111630] = { { 11000431, 1 }, { 11000432, 1 } }, -- Gcg104
	[111631] = { { 11000433, 1 }, { 11000434, 1 }, { 11000435, 1 }, { 11000436, 1 }, { 11000437, 1 } }, -- Gcg105
	[111801] = { { 11000252, 1 } }, -- Com0u1
	[111804] = { { 11000253, 1 }, { 11000255, 1 }, { 11000256, 1 } }, -- Com0u4
	[111810] = { { 11000261, 1 }, { 11000262, 1 } }, -- Com5u0
	[111811] = { { 11000265, 1 }, { 11000266, 1 } }, -- Com5u1
	[111816] = { { 11000413, 1 }, { 11000414, 1 }, { 11000415, 1 }, { 11000416, 1 }, { 11000417, 1 }, { 11000418, 1 }, { 11000419, 1 }, { 11000420, 1 } }, -- Gcu101
	[111817] = { { 11000406, 1 }, { 11000405, 1 } }, -- Gcu301
	[111820] = { { 11000412, 1 } }, -- Gcu304
	[111827] = { { 11000421, 1 } }, -- Gcu102
	[111830] = { { 11000431, 1 }, { 11000432, 1 } }, -- Gcu104
	[111831] = { { 11000433, 1 }, { 11000434, 1 }, { 11000435, 1 }, { 11000436, 1 }, { 11000437, 1 } }, -- Gcu105
};

-- The quest's story items go back when it is dropped (completed == false).
-- An item another of the player's quests also lists stays: that quest may
-- still need it. TakeBackItem takes no more than the player holds.
function returnQuestItems(player, quest, completed)
	if (completed) then
		return;
	end
	local questId = quest:getQuestId();
	local items = QUEST_STORY_ITEMS[questId];
	if (items == nil) then
		return;
	end
	for _, entry in ipairs(items) do
		local itemId, most = entry[1], entry[2];
		if (not otherQuestUses(player, questId, itemId)) then
			player:TakeBackItem(itemId, most);
		end
	end
end

function otherQuestUses(player, questId, itemId)
	for otherId, items in pairs(QUEST_STORY_ITEMS) do
		if (otherId ~= questId and player:HasQuest(otherId)) then
			for _, entry in ipairs(items) do
				if (entry[1] == itemId) then
					return true;
				end
			end
		end
	end
	return false;
end
