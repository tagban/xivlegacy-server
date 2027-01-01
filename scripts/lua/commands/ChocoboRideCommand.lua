--[[

ChocoboRideCommand Script

Handles mounting and dismounting the Chocobo and Goobbue.

onRentalExpired(player) is called by the server's ticker when a rented
chocobo's time is up, once the player is out of any event or warp (#981):
the same dismount as the chocobo icon, with the rental's own line.

The texts are the World Master's. The client fills in the chocobo's name
itself, from the name the server sends at zone-in.

--]]

local TEXT_CALL_CHOCOBO = 26001;
local TEXT_DISMOUNT_CHOCOBO = 26003; -- names the player's own bird
local TEXT_DISMOUNT_RENTAL = 26004;
local TEXT_RENTAL_EXPIRED = 26009;
local TEXT_CALL_GOOBBUE = 26019;
local TEXT_DISMOUNT_GOOBBUE = 26021;

function onEventStarted(player, actor, triggerName, isGoobbue)

	if (player:GetState() == 0) then
		if (isGoobbue ~= true) then
			player:ChangeMusic(83);
			player:SendGameMessage(GetWorldMaster(), TEXT_CALL_CHOCOBO, 0x20);
			player:SetMountState(1);
		else
			player:ChangeMusic(98);
			player:SendGameMessage(GetWorldMaster(), TEXT_CALL_GOOBBUE, 0x20);
			player:SetMountState(2);
		end

		player:ChangeSpeed(0.0, 5.0, 10.0, 10.0);
		player:ChangeState(15);
	else
		local text;
		if (player.rentalExpireTime ~= 0) then
			text = TEXT_DISMOUNT_RENTAL;
		elseif (player:GetMountState() == 1) then
			text = TEXT_DISMOUNT_CHOCOBO;
		else
			text = TEXT_DISMOUNT_GOOBBUE;
		end
		dismount(player, text);
	end

	player:EndEvent();

end

function onRentalExpired(player)
	dismount(player, TEXT_RENTAL_EXPIRED);
end

function dismount(player, text)
	player:ResetMusic(); -- your !setmusic pick, else the zone's music
	player:SendGameMessage(GetWorldMaster(), text, 0x20);
	player:SetMountState(0); -- also ends a rental
	player:ChangeSpeed(0.0, 2.0, 5.0, 5.0);
	player:ChangeState(0);
end
