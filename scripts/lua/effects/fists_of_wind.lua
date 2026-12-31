require("modifiers")

-- 1.23b: "Converts your attacks into wind attacks and grants a bonus to
-- movement speed and weaponskill recast times. Effect ends upon reuse. MP
-- is consumed while effect is active." The wind conversion isn't modeled.
-- Movement +10% is ours (unsourced); the weaponskill recast bonus is
-- applied by the server (FISTS_OF_WIND_RECAST). MP drain as Fists of Fire.
function onGain(owner, effect, actionContainer)
    owner.MultiplyMod(modifiersGlobal.MovementSpeed, 1.10);
    owner.SubtractMod(modifiersGlobal.Refresh, 1 + math.floor(owner.GetLevel() / 10));
end;

function onLose(owner, effect, actionContainer)
end;
