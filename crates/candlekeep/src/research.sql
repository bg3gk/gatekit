CREATE TABLE finding(
    revision INTEGER PRIMARY KEY REFERENCES revision,
    subject TEXT NOT NULL CHECK(length(subject)>0),
    digest TEXT NOT NULL UNIQUE CHECK(length(digest)=64 AND digest NOT GLOB '*[^0-9a-f]*'),
    fact TEXT NOT NULL CHECK(json_valid(fact)),
    provenance TEXT CHECK(provenance IS NULL OR json_valid(provenance))
) STRICT;
CREATE INDEX findings_by_subject ON finding(subject, revision);
CREATE INDEX finding_names ON finding(json_extract(fact,'$.name'), subject);
PRAGMA user_version=2;
