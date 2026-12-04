ALTER TABLE caddy_proxy_hosts ADD COLUMN upstream_read_timeout_ms INTEGER;
ALTER TABLE caddy_proxy_hosts ADD COLUMN upstream_write_timeout_ms INTEGER;
