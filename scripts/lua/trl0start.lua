--[[

Getting Started (Trl0u1 110142, Trl0l1 110140, Trl0g1 110141): the Adventurers' Guild
receptionists' guide to the guild counters. "Active for all players at all times" in 1.0,
so it is no journal quest here: the receptionists' own talk scripts run it (#665), the
same way Tataru runs Trl0l3 (trl0l3.lua).

The client's start event says two lines ("the guild offers several services; want an
explanation?") and asks which counter: 1 = guildleves, 2 = retainers, 3 = no thanks.
1 and 2 play the client's short explainer cutscene. A quest that has the receptionist
(Man0u1, a guild quest...) runs its own talk instead, as before.

If the static actor is missing, the receptionist keeps the default chatter line.
]]

TRL0_START = {
	[1000841] = {code = "Trl0u1", start = "processEventMomodiStart",  leve = "processEvent235", retainer = "processEvent240",
	             dft = "DftWil", default = "defaultTalkWithMomodi_001"},	-- Momodi, Ul'dah
	[1000137] = {code = "Trl0l1", start = "processEventBaderonStart", leve = "processEvent640", retainer = "processEvent650",
	             dft = "DftSea", default = "defaultTalkWithBaderon_001"},	-- Baderon, Limsa Lominsa
	[1000230] = {code = "Trl0g1", start = "processEventMiounneStart", leve = "processEvent225", retainer = "processEvent230",
	             dft = "DftFst", default = "defaultTalkWithMiounne_001"},	-- Miounne, Gridania
};

-- `quest` is the Trl0?1 handle when a quest script calls this; nil from an NPC script.
function trl0StartTalk(player, npc, quest)
	local t = TRL0_START[npc:GetActorClassId()];
	if (t == nil) then
		player:EndEvent();
		return;
	end
	local trl = quest or GetStaticActor(t.code);
	if (trl == nil) then
		callClientFunction(player, "delegateEvent", player, GetStaticActor(t.dft), t.default, nil, nil, nil);
		player:EndEvent();
		return;
	end
	local choice = callClientFunction(player, "delegateEvent", player, trl, t.start);
	if (choice == 1) then
		callClientFunction(player, "delegateEvent", player, trl, t.leve);
	elseif (choice == 2) then
		callClientFunction(player, "delegateEvent", player, trl, t.retainer);
	end
	player:EndEvent();
end
