--[[

PopulaceCampMaster Script

Functions:

defTalk(player, favAetheryte1, favAetheryte2, favAetheryte3, playerLevel, ?) - The main and only function for this npc. If favAetheryte1 == 0, will not ask to remove others.

--]]

require ("global")

function init(npc)
	return false, false, 0, 0;	
end

-- Favorite (registered) camps are not stored yet, so the dialogue gets no
-- favorites: with favAetheryte1 == 0 it never offers to drop one, and it no
-- longer lists two made-up camps. The player's level goes in for the fee lines.
function onEventStarted(player, npc, triggerName)
	callClientFunction(player, "defTalk", player, 0, 0, 0, player:GetHighestLevel());
	player:EndEvent();
end