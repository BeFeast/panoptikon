# Gateway management API: client key pins (CLI)

Status: **current** for the `panoptikon-gw` code in this repository. Pinning is
**off until an operator enables it**. A gateway without pins keeps the v1.1
behaviour (CA + CN). The steps below were verified over real mTLS both on
loopback (`gateway/tests/api.rs`) and on the isolated Proxmox Gateway lab VM,
including Controller (`panoptikon-server`) access surviving planned client-key
rotation (overlap, switch, cutover revoke, and service restarts). Never
rehearse them on a production router.

This page covers the `panoptikon-gw pki …` commands only. **Planned** in
[#977](https://git.oklabs.uk/BeFeast/panoptikon/issues/977): the full
procedures for CA compromise, planned CA rotation and complete local recovery,
plus a scripted, verified cutover.

Shell blocks start with variable assignments marked `# set this`. Replace those
values, and only those, before you run a block.

## Trust model

A request is accepted only when all of these hold:

1. **CA.** The client certificate chains to a CA in `ca.crt` in the API TLS
   directory (`/etc/panoptikon-gw/api`). Otherwise the TLS handshake fails.
2. **CN.** Its subject CN is in `management.api.allowed_client_cns`. Otherwise
   the API answers `403 client_not_allowed`.
3. **Key pin**, when pinning is enabled. The SHA-256 of the certificate's
   SubjectPublicKeyInfo is listed under that CN in
   `/etc/panoptikon-gw/api/clients.pins`. Otherwise the API answers
   `403 client_key_not_pinned`.

A key-pin refusal is answered at once and never involves the privileged
helper, so a revoked client cannot occupy the helper's connections. It is
logged to the journal of `panoptikon-gw-api`, rate-limited (`refused CN …
key sha256/…: not pinned`), and not written to the audit log.

The marker `/var/lib/panoptikon-gw/pins-enforced` keeps pinning enforced. It
lives outside the TLS directory, so replacing or restoring that directory
cannot turn enforcement off. While the marker exists, a missing, unreadable or
malformed `clients.pins` refuses every client, and the API refuses to start.

A pin covers one key. Each key may be pinned under one CN only. Print a pin
line with:

```sh
CERT=/srv/gw-ca/clients/controller/client.crt   # set this: a client certificate
panoptikon-gw pki pin --cert "$CERT"
```

`pki pin` fails with a non-zero exit, and prints nothing, if the file cannot be
read or holds no certificate.

## Commands that change pins

There are only two ways to change the gateway's pins:

- `pki pins-install --pin "<cn> sha256/…"` (repeatable) or `--from FILE`
  **adds** pins;
- `pki pins-revoke` and `pki pins-revoke-all` **remove** them.

Nothing replaces the whole list. Revoked keys also go on
`clients.pins.revoked` next to `clients.pins`, and `pki pins-install` refuses
any key on it, naming it, and then adds nothing at all. So neither an old copy
of the list nor a batch file prepared before the revoke can bring a revoked
key back. Adding a pin that is already
there changes nothing. All of these commands take one lock and validate the
result before it replaces `clients.pins` atomically: a key under one CN only,
at most 64 KiB. `pki pins-list` prints the installed list.

The CA host may keep a list of the pins it issued as an operator record. It is
never installed as a whole: pass only the pins you add, with `--pin`.

## Enable pins (migration)

On the gateway, add the pin of **every** client key in use, the Controller's
first. A first pin set without the Controller's key locks the Controller out.

```sh
CONTROLLER_PIN='panoptikon-controller sha256/q1Yk0o0Q5eMm0V0ar2c0Wq1oSx9aJ6cXyTnFq3n5c0E='   # set this: `pki pin` output for the Controller certificate
sudo panoptikon-gw pki pins-install --pin "$CONTROLLER_PIN"
sudo panoptikon-gw pki pins-list
```

Add any other client the same way. The first install writes the enforcement
marker. Then check that a Gateway page in the Controller still loads.

## Add a client

1. On the CA host:

   ```sh
   CA_DIR=/srv/gw-ca                 # set this: the CA directory
   OUT=/srv/gw-ca/clients/backup     # set this: an empty output directory
   CN=panoptikon-backup              # set this: the client CN
   panoptikon-gw pki issue-client --ca-dir "$CA_DIR" --out-dir "$OUT" --cn "$CN"
   ```

   The command prints the pin line of the new key.
2. If the CN is new, add it to `management.api.allowed_client_cns`. If the
   client is on a new host, add the host's address to
   `management.api.controller_ips`. Apply both with `panoptikon-gw apply-state`
   on the gateway.
3. Add the pin on the gateway:

   ```sh
   NEW_PIN='panoptikon-backup sha256/q1Yk0o0Q5eMm0V0ar2c0Wq1oSx9aJ6cXyTnFq3n5c0E='   # set this: the line printed in step 1
   sudo panoptikon-gw pki pins-install --pin "$NEW_PIN"
   ```

To rotate a client key, add the new key's pin first, switch the client to the
new key, then revoke the old pin.

## Revoke one key

```sh
SPKI='sha256/q1Yk0o0Q5eMm0V0ar2c0Wq1oSx9aJ6cXyTnFq3n5c0E='   # set this: pin of the key to revoke
sudo panoptikon-gw pki pins-revoke --spki "$SPKI"
```

This removes every entry with that key, under any CN, effective from the next
request, including on open connections, and puts the key on the revoked list.
To re-enable a revoked key on purpose (rare), run
`sudo panoptikon-gw pki pins-unrevoke --spki "$SPKI"` and then add its pin
again with `pki pins-install`. If you keep an operator record on the
CA host, mark the key as revoked there. That record is never installed, so it
cannot bring the key back.

## Revoke all

```sh
sudo panoptikon-gw pki pins-revoke-all
```

Every client key is refused from the next request on, including after
restarts. The API still starts. The old keys go on the revoked list (if the
command prints a warning, they could not be listed: never add them back). To
recover, enroll a replacement key and add
its pin with `pki pins-install --pin`. Access returns without a restart.

## Disable enforcement

```sh
sudo panoptikon-gw pki pins-disable
sudo systemctl restart panoptikon-gw-api
```

The first command removes the marker and `clients.pins`. Until the restart,
the running API refuses every client. Deleting `clients.pins` by hand does
**not** disable enforcement: it locks every client out.

## Server identity

```sh
SRV=/root/gw-server-new   # set this: directory with server.crt and server.key
sudo panoptikon-gw pki install-server --from "$SRV"
sudo systemctl restart panoptikon-gw-api
```

`install-server` checks:
- that the certificate and key match;
- that the certificate's SAN covers the gateway's configured API address
  (or each `--name` given). Without a configured name it prints a loud
  warning instead.

It writes `server.pem` (`root:panoptikon-gw-api 0640`) with a single rename.
Before that rename, the identity in use is saved as a backup,
`server.pem.prev.<UTC timestamp>`, synced to disk, and the command prints its
name. An identical backup is reused instead of a new one, and an existing
backup is never overwritten. Old backups are pruned only after the switch
succeeds. At most five are kept, and the newest one that loads is never
deleted. If the install is interrupted, the old identity is still a backup
(`--restore-previous`). Any legacy
`server.crt` and `server.key` stay in place, so an older binary still starts.

### Going back

Every command below keeps the identity it replaces as
`server.pem.undo`, and each is followed by
`sudo systemctl restart panoptikon-gw-api`.

- Back to the newest backup, or to a chosen one (list them with
  `ls /etc/panoptikon-gw/api/server.pem.prev.*`). A backup that does not load
  is refused and changes nothing. Restoring the identity already in use is a
  no-op, so a retry is harmless.

  ```sh
  sudo panoptikon-gw pki install-server --restore-previous
  BACKUP=server.pem.prev.20270101T120000.000000000Z   # set this: a backup file name
  sudo panoptikon-gw pki install-server --restore-previous="$BACKUP"
  ```

- Undo the last restore (puts `server.pem.undo` back):

  ```sh
  sudo panoptikon-gw pki install-server --undo-restore
  ```

- Serve the legacy `server.crt` + `server.key` again (only on request; an
  expired certificate is refused unless `--force` is added):

  ```sh
  sudo panoptikon-gw pki install-server --restore-legacy
  ```

### Controller server-key pins

The Controller always verifies the Gateway server certificate chain against the
API CA (`gateway_api_ca_cert_path`) and the hostname/IP in `gateway_api_url`.
When `gateway_api_server_pins` is non-empty (**Settings → Gateway API**), the
Controller also requires the leaf server certificate's SHA-256 SPKI digest to
match one of the configured `sha256/<base64>` pins. Leave the field empty for
CA-and-hostname-only verification. If the presented key does not match any
configured pin, the Controller rejects the connection with
`gateway_server_pin_mismatch` (no silent fallback to stale status).

Keep pins overlapping on every server-key rotation:

1. **Derive the new key's SPKI pin** from a trusted local copy of the new
   server certificate (the second token of `panoptikon-gw pki pin` is the
   `sha256/<base64>` pin):

   ```sh
   SRV=/root/gw-server-new   # set this: directory with the new server.crt
   panoptikon-gw pki pin --cert "$SRV/server.crt" | awk '{print $2}'
   ```

2. **Add the new pin alongside the current pin** in the Controller
   (**Settings → Gateway API → Gateway server SPKI pins**, one `sha256/<base64>`
   pin per line) and save **before** installing the new server certificate.
3. **Install the new server identity on the Gateway** and restart the API:

   ```sh
   SRV=/root/gw-server-new   # set this: directory with server.crt and server.key
   sudo panoptikon-gw pki install-server --from "$SRV"
   sudo systemctl restart panoptikon-gw-api
   ```

4. **Verify** that the Controller reads Gateway status without error using the
   new key.
5. **Remove the old pin** from `gateway_api_server_pins`, save, and verify
   Gateway status again.

On **CA compromise**: issue a replacement CA and server key, remove the
compromised CA from `gateway_api_ca_cert_path` at cutover, and remove any
compromised key pin from `gateway_api_server_pins`.

See also [Rotate the Gateway API server key](../gateway/README.md#rotate-the-gateway-api-server-key).
Before any `--restore-previous` rollback, make sure the pin of the key you go
back to is still listed in `gateway_api_server_pins`.
