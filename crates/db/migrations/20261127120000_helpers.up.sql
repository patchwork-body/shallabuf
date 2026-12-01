-- Encodes a UUID as a TypeID suffix (https://github.com/jetify-com/typeid, spec 0.3.0):
-- the 128 bits, preceded by two zero bits, read as 26 groups of 5 bits,
-- each written with the lowercase Crockford base32 alphabet.
CREATE FUNCTION typeid_suffix(id uuid) RETURNS text
LANGUAGE plpgsql IMMUTABLE STRICT PARALLEL SAFE
AS $$
DECLARE
    alphabet CONSTANT text := '0123456789abcdefghjkmnpqrstvwxyz';
    bits CONSTANT bit(130) := B'00' || ('x' || replace(id::text, '-', ''))::bit(128);
    suffix text := '';
BEGIN
    FOR position IN 0..25 LOOP
        suffix := suffix || substr(alphabet, substring(bits FROM position * 5 + 1 FOR 5)::bit(5)::int + 1, 1);
    END LOOP;

    RETURN suffix;
END;
$$;

-- Prefixed uuidv7(), e.g. typeid('usr') = 'usr_01jd4y8kzv8x6tq9n3w2r5c7ea'.
CREATE FUNCTION typeid(prefix text) RETURNS text
LANGUAGE plpgsql VOLATILE STRICT PARALLEL SAFE
AS $$
BEGIN
    IF prefix !~ '^[a-z]([a-z_]{0,61}[a-z])?$' THEN
        RAISE EXCEPTION 'invalid TypeID prefix: %', prefix;
    END IF;

    RETURN prefix || '_' || typeid_suffix(uuidv7());
END;
$$;

-- Keeps a table's updated_at current; each table opts in with its own trigger.
CREATE FUNCTION set_updated_at() RETURNS trigger
LANGUAGE plpgsql
AS $$
BEGIN
    NEW.updated_at = now();
    RETURN NEW;
END;
$$;
