require ("global")

--[[

JournalCommand Script

Fired when you try to abandon a quest

--]]

function onEventStarted(player, command, triggerName, questId)		
	
	-- The player's own Abandon: the server refuses it for a quest that
	-- would never be offered again.
	player:AbandonQuestFromJournal(questId);
	player:EndEvent();
	
end