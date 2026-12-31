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
