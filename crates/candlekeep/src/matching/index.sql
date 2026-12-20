PRAGMA application_id=1129007448;
PRAGMA user_version=1;

CREATE TABLE index_status(
    image TEXT PRIMARY KEY,
    algorithm TEXT NOT NULL,
    product TEXT NOT NULL,
    build TEXT NOT NULL,
    variant TEXT NOT NULL,
    source TEXT NOT NULL,
    indexed INTEGER NOT NULL CHECK(indexed >= 0),
    skipped INTEGER NOT NULL CHECK(skipped >= 0)
) STRICT;

CREATE TABLE function_index(
    image TEXT NOT NULL REFERENCES index_status ON DELETE CASCADE,
    rva INTEGER NOT NULL,
    length INTEGER NOT NULL CHECK(length > 0),
    instruction_count INTEGER NOT NULL,
    fingerprint BLOB NOT NULL CHECK(length(fingerprint)=32),
    shape BLOB NOT NULL CHECK(length(shape)=32),
    anchors BLOB NOT NULL CHECK(length(anchors)%36=0),
    PRIMARY KEY(image, rva)
) STRICT;
CREATE INDEX function_by_fingerprint ON function_index(image, fingerprint, rva);
CREATE INDEX function_by_shape ON function_index(image, shape, rva);
