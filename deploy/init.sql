-- The user of the API is no superuser: row level security must hold for it.
CREATE ROLE stowra LOGIN PASSWORD 'stowra' CREATEDB CREATEROLE;
CREATE DATABASE stowra OWNER stowra;
