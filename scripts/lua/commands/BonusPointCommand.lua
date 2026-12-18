--[[

BonusPointCommand Script: the Point Allotment window (#796).

The client's operateUI(earned, perStatCap, str, vit, dex, int, mnd, pie)
shows earned minus what is allotted as the points left, and returns
(confirmed, str, vit, dex, int, mnd, pie): the new totals. The server keeps
them for the current class (crate::runtime::bonus_points) and refuses any
that go down or pass the earned total.

--]]

require ("global")

function onEventStarted(player, actor, triggerName)
	local earned, cap, str, vit, dex, int, mnd, pie = player:GetBonusPoints();
	local ok, nStr, nVit, nDex, nInt, nMnd, nPie = callClientFunction(player, "delegateCommand", actor, "operateUI", earned, cap, str, vit, dex, int, mnd, pie);

	if (ok and nStr ~= nil) then
		player:SetBonusPoints(nStr, nVit or vit, nDex or dex, nInt or int, nMnd or mnd, nPie or pie);
	end

	player:EndEvent();
end
