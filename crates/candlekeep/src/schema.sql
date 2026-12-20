CREATE TABLE image(
    sha256 TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    product TEXT NOT NULL,
    build TEXT NOT NULL,
    variant TEXT NOT NULL,
    image_size INTEGER NOT NULL CHECK(image_size > 0)
) STRICT;

CREATE TABLE symbol(
    id INTEGER PRIMARY KEY,
    kind TEXT NOT NULL,
    name TEXT,
    revision INTEGER NOT NULL
) STRICT;

CREATE TABLE revision(
    revision INTEGER PRIMARY KEY,
    kind TEXT NOT NULL,
    symbol INTEGER REFERENCES symbol,
    author TEXT NOT NULL
) STRICT;

CREATE TABLE alias(
    symbol INTEGER NOT NULL REFERENCES symbol,
    name TEXT NOT NULL,
    PRIMARY KEY(symbol, name)
) STRICT;

CREATE TABLE note(
    revision INTEGER PRIMARY KEY REFERENCES revision,
    symbol INTEGER NOT NULL REFERENCES symbol,
    author TEXT NOT NULL,
    text TEXT NOT NULL
) STRICT;
CREATE INDEX notes_by_symbol ON note(symbol, revision);

CREATE TABLE binding(
    symbol INTEGER NOT NULL REFERENCES symbol,
    image TEXT NOT NULL REFERENCES image,
    rva INTEGER NOT NULL CHECK(rva >= 0),
    length INTEGER CHECK(length IS NULL OR length > 0),
    method TEXT NOT NULL,
    evidence TEXT NOT NULL,
    PRIMARY KEY(symbol, image, rva)
) STRICT;
CREATE INDEX binding_by_address ON binding(image, rva, symbol);

CREATE TABLE binding_evidence(
    revision INTEGER PRIMARY KEY REFERENCES revision,
    symbol INTEGER NOT NULL REFERENCES symbol,
    image TEXT NOT NULL REFERENCES image,
    rva INTEGER NOT NULL,
    author TEXT NOT NULL,
    text TEXT NOT NULL,
    length INTEGER
) STRICT;
CREATE INDEX evidence_by_binding ON binding_evidence(symbol, image, rva, revision);

CREATE TABLE excluded_binding(
    symbol INTEGER NOT NULL REFERENCES symbol,
    image TEXT NOT NULL REFERENCES image,
    rva INTEGER NOT NULL,
    PRIMARY KEY(symbol, image, rva)
) STRICT;

PRAGMA application_id=1129204555;
PRAGMA user_version=1;
