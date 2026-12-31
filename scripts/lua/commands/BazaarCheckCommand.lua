--[[

BazaarCheckCommand Script

Opens another player's bazaar (#914). The client's browse window
(processChackBazaar) then asks the server for the seller's bag 7 itself
(packet 0x0131), and shows "Loading..." until it arrives.

--]]

require ("global")

function onEventStarted(player, actor, triggerName, name, arg1, arg2, arg3, bazaarActorId)
	if (not BazaarEnabled()) then
		notYetAvailable(player, BAZAAR_NOT_AVAILABLE);
		return;
	end
	callClientFunction(player, "delegateCommand", GetStaticActor("BazaarCheckCommand"), "processChackBazaar");
	player:EndEvent();
end
