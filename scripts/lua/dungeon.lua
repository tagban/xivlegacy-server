require ("global")
require ("dungeon_spawns")

--[[

The 1.0 dungeons: each run is a copy of its own, for a party or a solo
player (content_instance on the server). Entering builds the copy in the
dungeon's zone, spawns its monsters there (DUNGEON_SPAWNS, from seed 130)
and brings the player's party members in the same zone along; leaving hands
the copy to whoever is still inside, or ends it.

Directors are the client's own for each dungeon (director/instanceraid and
director/occupancy in the client scripts). Entry points are inside each
dungeon by its first door or barrier; exits put you at the nearest camp's
aetherial gate. Retail queued you through NPCs by each entrance (Toto-Rak's
Bloisirant in the South Shroud, for one) during the Grand Company quests;
Sir Tristechambel at Teriggan's Stand and an Immortal Flames sentry at
Cutter's Pass also take anyone who meets the 1.21 rules into the Aurum
Vale and Cutter's Cry (OPEN_RAIDS). GMs use !dungeon.

]]

DUNGEONS = {
	totorak = {
		zone = 159, name = "Totorak", content = "SimpleContentDungeonTotorak",
		director = "Occupancy/RaidFst0Dungeon03",
		entry = {885.0, -22.7, 651.0, 1.57},		-- the entrance door
		exit = {154, 991.0, -11.8, 604.0, 0.0},		-- Silent Arbor, South Shroud
	},
	dzemael = {
		zone = 231, name = "Dzemael", content = "SimpleContentDungeonDzemael",
		director = "Occupancy/RaidRoc0Dungeon01",
		entry = {64.0, 181.25, 192.0, 3.14},		-- the Chocobo Stables door
		exit = {143, -517.0, 207.9, 547.0, 0.0},	-- Boulder Downs, Coerthas Central Highlands
	},
	aurum = {
		zone = 245, name = "AurumVale", content = "SimpleContentDungeonAurumVale",
		director = "InstanceRaid/InstanceRaidAurumVale",
		entry = {-686.9, 171.3, 1359.9, 0.0},		-- the Golden Pools' south barrier
		exit = {147, -1.0, 144.1, 1377.0, 0.0},		-- Teriggan's Stand, Coerthas Central Lowlands
	},
	cutters = {
		zone = 246, name = "CuttersCry", content = "SimpleContentDungeonCuttersCry",
		director = "InstanceRaid/InstanceRaidCuttersCry",
		entry = {-911.0, 250.8, -1532.5, -1.57},	-- the east mouth (layout marker in1)
		exit = {173, -710.0, 280.4, -2208.0, 0.0},	-- Cutter's Pass, Northern Thanalan
	},
	-- Not a dungeon: Ifrit's battle for the Grand Companies' It Kills with
	-- Fire (Gc?101), entered through Louisoix's aetherial gate at Apkallus
	-- Falls, where his magicks bring you back after.
	embers = {
		zone = 240, name = "BowlOfEmbers", content = "SimpleContentBowlOfEmbers",
		director = "InstanceRaid/InstanceRaidLesserIfrit",
		limit = 30,								-- retail minutes on the duty timer (the director's TIME_LIMIT; RaidLimitSeconds scales both)
		entry = {2483.0, 248.3, 2194.0, 0.0},		-- the west edge of the Bowl, from cut scene GC010110
		exit = {206, 14.0, 22.2, -1552.0, 0.0},		-- Apkallus Falls, Gridania
	},
	-- Ifrit grown stronger, for Louisoix's Ifrit Bleeds, We Can Kill It
	-- (Sum6a0): the Bowl of Embers (Hard), the client's raid list entry 3.
	-- Same map and zone as the GC battle; entered through the Amalj'aa's
	-- beastman aetheryte in the cave under Camp Broken Water, where you
	-- return after. A second battle on a zone sets "second", so the zone's
	-- own lookup (Return, the GC directors' leaveDungeon) keeps its first.
	embers_hard = {
		zone = 240, name = "BowlOfEmbers", content = "SimpleContentBowlOfEmbersHard",
		director = "InstanceRaid/InstanceRaidNormalIfrit", second = true,
		limit = 30,								-- retail minutes on the duty timer (the director's TIME_LIMIT; RaidLimitSeconds scales both)
		entry = {2483.0, 248.3, 2194.0, 0.0},		-- the west edge of the Bowl, as the GC battle
		exit = {174, 1650.0, 251.9, 1070.0, 1.57},	-- the beastman aetheryte's cave, Southern Thanalan
	},
	-- Garuda's battle for the Grand Companies' In for Garuda Wakening
	-- (Gc?104), entered through the beastman aetheryte at the north-east tip
	-- of Feathergorge, where you return after.
	howling = {
		zone = 239, name = "HowlingEye", content = "SimpleContentHowlingEye",
		director = "InstanceRaid/InstanceRaidLesserGaruda",
		limit = 30,								-- retail minutes on the duty timer (the director's TIME_LIMIT; RaidLimitSeconds scales both)
		entry = {1508.0, 302.0, -274.0, -1.16},	-- the bowl's east rim
		exit = {143, 1027.0, 290.8, -137.0, 0.0},	-- Feathergorge, Coerthas Central Highlands
	},
	-- Garuda grown stronger, for Louisoix's Taming the Tempest (Sum6g0): the
	-- Howling Eye (Hard), the client's raid list entry 11. Same map and zone
	-- as the GC battle ("second"); entered through the Ixal's beastman
	-- aetheryte in the cave north-east of Natalan, where you return after.
	howling_hard = {
		zone = 239, name = "HowlingEye", content = "SimpleContentHowlingEyeHard",
		director = "InstanceRaid/InstanceRaidNormalGaruda", second = true,
		limit = 30,								-- retail minutes on the duty timer (the director's TIME_LIMIT; RaidLimitSeconds scales both)
		entry = {1508.0, 302.0, -274.0, -1.16},	-- the bowl's east rim, as the GC battle
		exit = {143, 1196.0, 297.7, -130.0, 3.14},	-- the beastman aetheryte's cave, Coerthas Central Highlands
	},
	-- Good King Moggle Mog XII's court, for Louisoix's A Feast of Fools
	-- (Sum6m0): Thornmarch, the client's raid list entry 5, on the West
	-- Shroud map. Pukwa Pika opens the ward south of Turning Leaf, where
	-- you return after.
	thornmarch = {
		zone = 238, name = "Thornmarch", content = "SimpleContentThornmarch",
		director = "InstanceRaid/InstanceRaidDarkMoogle",
		limit = 30,								-- retail minutes on the duty timer (the director's TIME_LIMIT; RaidLimitSeconds scales both)
		entry = {-2368.0, -23.2, -860.0, 3.14},	-- the moogle ring's north side (layout isgrp_mog_ring)
		exit = {153, -1342.0, -16.0, 350.0, 3.14},	-- before Pukwa Pika, south of Turning Leaf
	},
	-- The Grand Companies' assault on Castrum Novum's lunar transmitter
	-- (United We Stand, Gc?106), entered through the aetherial gate in Jagged
	-- Crest Cave, where you return after.
	castrum = {
		zone = 251, name = "CastrumNovum", content = "SimpleContentCastrumNovum",
		director = "InstanceRaid/InstanceRaidBeaconBattle",
		limit = 60,								-- retail minutes on the duty timer (the director's TIME_LIMIT; RaidLimitSeconds scales both)
		entry = {0.0, 8.5, 1.5, 0.0},				-- the tower's south approach
		exit = {190, -360.0, -15.5, -38.0, -1.57},	-- Jagged Crest Cave, Mor Dhona
	},
	-- Nael van Darnus's battle for the Grand Companies' To Kill a Raven
	-- (Gc?107), reached aboard the Enterprise from the clearing before the
	-- Lotus Stand, where it sets you down after.
	rivenroad = {
		zone = 257, name = "Rivenroad", content = "SimpleContentRivenroad",
		director = "InstanceRaid/InstanceRaidLesserWhiteGeneral",
		limit = 60,								-- retail minutes on the duty timer (the director's TIME_LIMIT; RaidLimitSeconds scales both)
		entry = {0.0, 0.0, -8.0, 0.0},				-- the Allagan dais's south side
		exit = {206, -202.0, 22.4, -1608.5, 1.57},	-- the clearing before the Lotus Stand, Gridania
	},
	-- Nael van Darnus again, for The Raven, Nevermore (Sum6w0): Rivenroad
	-- (Hard), the client's raid list entry 16. Same map and zone as the GC
	-- battle ("second"); Serpent Private Dauremant puts you aboard the
	-- Enterprise in Gridania, where it sets you down after.
	rivenroad_hard = {
		zone = 257, name = "Rivenroad", content = "SimpleContentRivenroadHard",
		director = "InstanceRaid/InstanceRaidNormalWhiteGeneral", second = true,
		limit = 30,								-- retail minutes on the duty timer (the director's TIME_LIMIT; RaidLimitSeconds scales both)
		entry = {0.0, 0.0, -8.0, 0.0},				-- the Allagan dais's south side, as the GC battle
		exit = {155, 61.5, -7.0, -1212.0, 0.0},		-- between Serpent Privates Hodder and Dauremant, Adventurers' Guild, Gridania
	},
}

local function byZone(zoneId)
	for _, d in pairs(DUNGEONS) do
		if d.zone == zoneId and not d.second then return d end
	end
end

-- The entrance of the instanced dungeon in this zone ({x, y, z, rot}), or
-- nil. Return (TeleportCommand) lands here inside a copy.
function dungeonEntrance(zoneId)
	local d = byZone(zoneId);
	if d == nil or DUNGEON_SPAWNS[zoneId] == nil then return nil end
	return d.entry;
end

function enterDungeon(player, key)
	local d = DUNGEONS[key];
	if d == nil then return end
	local area = player.CurrentArea:CreateContentArea(player,
		"/Area/PrivateArea/Content/PrivateAreaMasterSimpleContent",
		d.name, d.content, d.director, d.zone);
	if area == nil then return end
	local director = area:GetContentDirector();
	player:AddDirector(director);
	director:StartDirector(false);
	-- Open the director's notice event like the quest duties do; the
	-- director's onEventStarted ends it once the player is in.
	player:KickEvent(director, "noticeEvent", true);
	player:SetLoginDirector(director);
	-- Spawn type 15, a normal zone change: the 0x10 the quest duties use for
	-- same-map warps leaves a cross-zone entry stuck on Now Loading.
	GetWorldManager():DoZoneChangeContentParty(player, area,
		d.entry[1], d.entry[2], d.entry[3], d.entry[4], 15);
end

-- Patch 1.21 opened the Aurum Vale and Cutter's Cry to anyone as instanced
-- raids: Disciples of War or Magic of level 45 and up, and for the Vale,
-- one of the three "Into the Dark" Grand Company quests (Com5l1/g1/u1)
-- done. Toto-Rak and Dzemael Darkhold stayed quest dungeons, entered only
-- through the Grand Company quests. raid is the client's raid list entry
-- for askEnterInstanceRaid, which only an InstanceRaidGuide actor can ask,
-- and only from a talk: asked from a push circle, the client answers no at
-- once without showing it. Each entrance has its guide: Sir Tristechambel
-- at Teriggan's Stand (Aurum Vale) and an Immortal Flames sentry at
-- Cutter's Pass (Cutter's Cry, the client's InstanceRaidGuideCuttersCry).
-- The whole party is checked: everyone standing in the zone comes along
-- (DoZoneChangeContentParty), so everyone must meet the rule.
OPEN_RAIDS = {
	aurum	= { raid = 6, level = 45, quests = {111411, 111611, 111811} },
	cutters	= { raid = 7, level = 45 },
};

local function mayEnterOpenRaid(player, rule)
	if not (player:IsDiscipleOfWar() or player:IsDiscipleOfMagic()) then return false end
	if player:GetHighestLevel() < rule.level then return false end
	if rule.quests == nil then return true end
	for _, id in ipairs(rule.quests) do
		if player:IsQuestCompleted(id) then return true end
	end
	return false
end

-- An entrance's guide (an InstanceRaidGuide NPC, by talk) for players
-- no quest sends in: the client's own entry prompt, then the 1.21 rules
-- for the talker and every party member who would come along.
function enterOpenRaid(player, key)
	local rule = OPEN_RAIDS[key];
	if rule ~= nil and callClientFunction(player, "askEnterInstanceRaid", rule.raid) then
		local short = {};
		if not mayEnterOpenRaid(player, rule) then table.insert(short, "you") end
		for _, member in ipairs(player:GetPartyMembersInZone()) do
			if not mayEnterOpenRaid(member, rule) then table.insert(short, member:GetName()) end
		end
		if #short == 0 then
			player:EndEvent();
			enterDungeon(player, key);
			return;
		end
		local need = string.format("Only Disciples of War or Magic of level %d or higher", rule.level);
		if rule.quests ~= nil then
			need = need .. " who have completed \"Into the Dark\"";
		end
		player:SendMessage(MESSAGE_TYPE_SYSTEM, "", need .. " may enter. Not yet: " .. table.concat(short, ", ") .. ".");
	end
	player:EndEvent();
end

-- key names the battle when its zone holds more than one (a "second").
function leaveDungeon(player, key)
	local d = (key ~= nil and DUNGEONS[key]) or byZone(player:GetZoneID());
	player:LeaveContent();
	if d ~= nil then
		GetWorldManager():DoZoneChange(player, d.exit[1], nil, 0, 15, d.exit[2], d.exit[3], d.exit[4], d.exit[5]);
	end
end

-- Raid duty timers (#710). The director's startEvent hands the client the
-- limit, and the client counts it down; when it runs out, the duty has failed.
-- Everyone in the copy is put out without the clear, and the quest stays at
-- its step before the fight, so it can be tried again. A raid's content
-- script starts the copy's clock in onCreate and checks it in onUpdate.
-- Clocks are kept per copy (contentArea:GetId()), so party members are timed
-- with the copy, and a clock dies with its copy: the engine calls no
-- onDestroy, so a new copy's start drops every clock a minute past its time
-- (a live copy's onUpdate puts it out long before that), and a copy id handed
-- out again starts over with a fresh clock.
RAID_GRACE = 5;		-- seconds; the client's countdown starts a moment after onCreate
RAID_STALE = 60;	-- seconds past its deadline before an unchecked clock is dropped
-- The client's own "There are <N> minutes remaining." Before the fight the
-- NPCs name the retail limit, built into the client's text (Pukwa Pika's
-- "30 minutes" ignores the number it's given), so when [raids]
-- time_limit_multiplier isn't 1 each player gets this line once on arrival.
RAID_TEXT_TIME_REMAINING = 25018;
raidClock = {};

function startRaidClock(contentArea, key)
	local now = os.time();
	for id, clock in pairs(raidClock) do
		if now >= clock.deadline + RAID_STALE then raidClock[id] = nil end
	end
	raidClock[contentArea:GetId()] = { key = key, deadline = now + RaidLimitSeconds(DUNGEONS[key].limit) + RAID_GRACE };
end

function checkRaidClock(area)
	local id = area:GetId();
	local clock = raidClock[id];
	if clock == nil then return end
	local now = os.time();
	if now < clock.deadline then
		-- RaidLimitSeconds(1) is 60 only at the retail multiplier.
		if RaidLimitSeconds(1) ~= 60 then
			clock.told = clock.told or {};
			local left = math.max(1, math.ceil((clock.deadline - RAID_GRACE - now) / 60));
			for player in area:GetPlayers() do
				if player and not clock.told[player.actorId] then
					clock.told[player.actorId] = true;
					player:SendGameMessage(GetWorldMaster(), RAID_TEXT_TIME_REMAINING, 0x20, left);
				end
			end
		end
		return;
	end
	raidClock[id] = nil;
	for player in area:GetPlayers() do
		if player then
			player:SetMod(modifiersGlobal.MinimumHpLock, 0);
			leaveDungeon(player, clock.key);
		end
	end
end

-- A content script's onCreate: the dungeon's monsters, into this copy.
function spawnDungeon(player, contentArea, director, zoneId)
	director:AddMember(player);
	-- The copy's own doors and barriers (DoorServer spawns of the zone),
	-- opened and closed per copy by the server.
	contentArea:SpawnMapObjects();
	local ranges = DUNGEON_SPAWNS[zoneId];
	if ranges == nil then return end
	for _, range in ipairs(ranges) do
		for id = range[1], range[2] do
			GetWorldManager().SpawnBattleNpcById(id, contentArea);
		end
	end
end
