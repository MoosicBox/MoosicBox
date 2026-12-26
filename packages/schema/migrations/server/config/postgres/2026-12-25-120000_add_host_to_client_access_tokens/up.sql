-- The tunnel server a token is for, such as `https://tunnel.example.com`. It's
-- never sent to another one. Tokens from before this was kept get the tunnel
-- server in use when the server next starts.
ALTER TABLE client_access_tokens ADD COLUMN host TEXT DEFAULT NULL;
