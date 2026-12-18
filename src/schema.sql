CREATE TABLE IF NOT EXISTS site (
    id INTEGER PRIMARY KEY CHECK(id=1), data TEXT NOT NULL CHECK(json_valid(data))
);
CREATE TABLE IF NOT EXISTS notes (
    id TEXT PRIMARY KEY, slug TEXT NOT NULL UNIQUE, path TEXT UNIQUE,
    status TEXT NOT NULL CHECK(status IN ('draft','published','offline','trash')),
    previous TEXT, draft_file TEXT NOT NULL, published_file TEXT, public_index TEXT, first_public TEXT,
    public_updated TEXT, updated TEXT NOT NULL,
    CHECK(status NOT IN ('offline','published') OR published_file IS NOT NULL),
    CHECK((published_file IS NULL) = (path IS NULL)),
    CHECK((status = 'trash') = (previous IS NOT NULL))
);
CREATE INDEX IF NOT EXISTS notes_public ON notes(status,first_public DESC,path);
CREATE TABLE IF NOT EXISTS media (
    name TEXT PRIMARY KEY, mime TEXT NOT NULL, file TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS image_refs (
    note_id TEXT NOT NULL REFERENCES notes(id) ON DELETE CASCADE,
    version TEXT NOT NULL, name TEXT NOT NULL, PRIMARY KEY(note_id,version,name)
);
CREATE INDEX IF NOT EXISTS image_name ON image_refs(name,version);
CREATE TABLE IF NOT EXISTS sessions (token_hash TEXT PRIMARY KEY, expires INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS log (id INTEGER PRIMARY KEY, time TEXT NOT NULL, action TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS reads (
    note_id TEXT NOT NULL REFERENCES notes(id) ON DELETE CASCADE, visitor TEXT NOT NULL, at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS read_visitor ON reads(note_id,visitor,at DESC);
CREATE INDEX IF NOT EXISTS read_time ON reads(note_id,at);
CREATE TABLE IF NOT EXISTS likes (
    note_id TEXT NOT NULL REFERENCES notes(id) ON DELETE CASCADE, visitor TEXT NOT NULL, at INTEGER NOT NULL,
    PRIMARY KEY(note_id,visitor)
);
CREATE INDEX IF NOT EXISTS like_time ON likes(note_id,at);
