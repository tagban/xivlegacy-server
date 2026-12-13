require ("global")
require ("trl0start")

--[[

Quest Script

Name:	Getting Started (Momodi)
Code:	Trl0u1
Id:		110142

Enables the "Getting Started" option on Momodi.
* NOTE: This quest is active for all players at all times. The receptionist's
  own talk script runs it (trl0start.lua, #665).
]]

function onTalk(player, quest, npc, eventName)
	trl0StartTalk(player, npc, quest);
end

function IsQuestENPC(player, quest, npc)
	return npc:GetActorClassId() == 1000841;
end