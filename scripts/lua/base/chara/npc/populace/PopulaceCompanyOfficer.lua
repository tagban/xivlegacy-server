--[[

PopulaceCompanyOfficer Script

xtx_gcRank for GC Rank values

Functions:

eventTalkWelcome()                              - Welcome, then "too raw, come back later" (below the test quest's level)
eventTalkWelcomeQuest()                         - Welcome alone (eligible, test quest not done)
eventTalkPreJoin()                              - "Do not disappoint us": to a recruit
eventTalkExclusive()                            - Brush-off for another company's members
eventTalkJoinedOnly()                           - Salute and "never forget whose standard you fight under"
eventTalkJoined(gcRank, gcRank,  isCanAfford, isShowPromotion)  - Menu to ask about/for promotion

eventDoRankUp(gcRank, gcRank)                   - Plays the join/rank-up effect and opens the GC window
eventRankUpDone(???, ???)                       - Has your character do the GC salute?  Values seem to do nothing?
eventRankCategoryUpBefore(gcRank)               - 11/21/31  - Mentions which GC quest you need to clear to continue promotion
eventRankCategoryUpAfter()                      - Follow-up dialog after ranking up
eventTalkQuestUncomplete()                      - Quest prerequisite dialog for ranking up to Second Lieutenant (1.23b rank cap)
eventTalkFestival()                             - Foundation Day 2011 event dialog.  Server needs to reward 1000 GC seals after.
eventTalkFestival2()                            - Foundation Day 2011 event dialog.  Seems to reward more seals, unsure how many.
eventTalkFestival2012(value)                    - Foundation Day 2012 event dialog.  Rewards amount of seals dictated by value, retail used 5000.

eventTalkStepBreak()                            - Resets NPC target/facing
--]]

require ("global")
require ("gcseals")

function init(npc)
	return false, false, 0, 0;	
end

gcOfficer = { 
[1500199] = 1, -- Limsa Officer
[1500200] = 2, -- Grid Officer
[1500198] = 3, -- Flame Officer
}

GC_TEST_LEVEL = 22;

function onEventStarted(player, npc, triggerName)

    npcId = npc:GetActorClassId();
    -- A quest on offer here, or one underway that uses the officer, answers
    -- the talk itself (the server runs quest hooks after this script).
    if player:HasQuestNpc(npcId) then
        return;
    end
    -- The company salute (the officer's one emote condition, seed 190) only
    -- means something to a quest that asks for it.
    if string.sub(triggerName, 1, 5) == "emote" then
        player:EndEvent();
        return;
    end

    local npcGC = gcOfficer[npcId];
    local sworn = GetSwornGC(player);

    if sworn == npcGC then
        GCOfficerPromotionTalk(player, npcGC);
    elseif sworn ~= 0 then
        callClientFunction(player, "eventTalkExclusive");
    elseif IsGCRecruit(player, npcGC) then
        -- A recruit with nothing to hand in: live up to the name.
        callClientFunction(player, "eventTalkPreJoin");
    elseif player:GetHighestLevel() < GC_TEST_LEVEL then
        -- "Too raw": come back with a reputation.
        callClientFunction(player, "eventTalkWelcome");
    else
        callClientFunction(player, "eventTalkWelcomeQuest");
    end
    callClientFunction(player, "eventTalkStepBreak");
    player:EndEvent();
end
