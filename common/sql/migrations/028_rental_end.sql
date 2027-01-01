-- A rented chocobo outlives a relog (#987): when the rental ends, in unix
-- seconds (0 = none). It runs on real time, so time offline uses it up; at
-- the next zone-in that allows riding the player is back on the bird.
ALTER TABLE characters_chocobo
    ADD COLUMN rentalExpireTime BIGINT NOT NULL DEFAULT 0 AFTER chocoboName;
