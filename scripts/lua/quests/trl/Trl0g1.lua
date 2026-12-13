require ("global")
require ("trl0start")

--[[

Quest Script

Name: 	Getting Started (Mother Miounne)
Code: 	Trl0g1
Id: 	110141

Enables the "Getting Started" option on Miounne.
* NOTE: This quest is active for all players at all times. The receptionist's
  own talk script runs it (trl0start.lua, #665).
]]

function onTalk(player, quest, npc, eventName)
	trl0StartTalk(player, npc, quest);
end

function IsQuestENPC(player, quest, npc)
	return npc:GetActorClassId() == 1000230;
end