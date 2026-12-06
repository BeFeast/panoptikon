# Gateway management API: client key pins (CLI)

Status: **current** for the `panoptikon-gw` code in this repository. Pinning is
**off until an operator enables it**. A gateway without pins keeps the v1.1
behaviour (CA + CN). The steps below were verified over real mTLS both on
loopback (`gateway/tests/api.rs`) and on the isolated Proxmox Gateway lab VM,
including Controller (`panoptikon-server`) access surviving planned client-key
rotation (overlap, switch, cutover revoke, and service restarts). Never
rehearse them on a production router.

This page covers the `panoptikon-gw pki …` commands and the scripted, verified
CA cutover (`panoptikon-gw pki cutover`) for CA compromise, planned CA
rotation, and recovery ([#977](https://git.oklabs.uk/BeFeast/panoptikon/issues/977)).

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

On **CA compromise**: use the scripted cutover below to replace the CA, server
identity, and client pins in one verified step, then remove the compromised CA
from `gateway_api_ca_cert_path` and any compromised key pin from
`gateway_api_server_pins`.

See also [Rotate the Gateway API server key](../gateway/README.md#rotate-the-gateway-api-server-key).
Before any `--restore-previous` rollback, make sure the pin of the key you go
back to is still listed in `gateway_api_server_pins`.

## CA compromise (scripted, verified cutover)

Use `panoptikon-gw pki cutover` to replace `ca.crt`, `server.pem`, and
`clients.pins` in one command under full gateway exclusion. Never chain manual
`cp`/`rm -rf`/`systemctl` commands for a CA cutover, and never use
`openssl ... | base64` pipelines to compute pins (use `panoptikon-gw pki pin`
exclusively, which fails closed on read or parse errors).

### 1. Immediate containment (if the CA key is actively abused)

On the gateway, revoke every client key immediately:

```sh
sudo panoptikon-gw pki pins-revoke-all
```

### 2. Inventory every client

On the gateway, list every allowed client CN and currently pinned key so no
secondary client (backup controller, automation host) is left behind:

```sh
sudo panoptikon-gw pki pins-list
```

Record every client CN from `management.api.allowed_client_cns` in the active
desired state as well.

### 3. Issue the replacement CA, server, and client certificates

On the offline CA host (never on the gateway), initialize a new CA, issue the
replacement server certificate with the gateway's API IP/DNS SAN, and issue a
new client certificate for **every** client in your inventory. Build the
replacement pins file strictly from the freshly issued client certificates
(never from an old master pin list):

```sh
NEW_CA=/srv/gw-ca-v2                        # set this: new CA directory (must not exist)
NEW_SRV=/srv/gw-ca-v2/server                # set this: empty output directory for server cert
GW_API_IP=192.0.2.1                         # set this: gateway management API listen IP
NEW_CLI_CTRL=/srv/gw-ca-v2/clients/ctrl     # set this: empty output directory for Controller
NEW_PINS=/srv/gw-ca-v2/replacement.pins     # set this: output file for replacement client pins

panoptikon-gw pki init --dir "$NEW_CA" --cn "Panoptikon Gateway API CA v2"
panoptikon-gw pki issue-server --ca-dir "$NEW_CA" --out-dir "$NEW_SRV" --cn "panoptikon-gw" --ip "$GW_API_IP"
panoptikon-gw pki issue-client --ca-dir "$NEW_CA" --out-dir "$NEW_CLI_CTRL" --cn "panoptikon-controller"

# Repeat `issue-client` for every other client in your inventory, then collect pins:
panoptikon-gw pki pin --cert "$NEW_CLI_CTRL/client.crt" > "$NEW_PINS"
```

Derive the new server SPKI pin for the Controller's `gateway_api_server_pins`:

```sh
NEW_SRV=/srv/gw-ca-v2/server                # set this: directory with new server.crt
panoptikon-gw pki pin --cert "$NEW_SRV/server.crt" | awk '{print $2}'
```

### 4. Deliver replacement credentials to every client before cutover

Copy each client's new `client.crt`, `client.key`, and `ca.crt` to its host
(Controller and every other client from step 2) into a staged path before
stopping the gateway API. Do **not** clear `gateway_api_url` or try to use
Gateway pages in the Controller while the gateway API is stopped during
cutover. If `gateway_api_server_pins` is configured on the Controller, add the
new server SPKI pin alongside the old one before cutover (overlap).

Copy `NEW_SRV` (`ca.crt`, `server.crt`, `server.key`) and `NEW_PINS` to a
root-only staging directory on the gateway.

### 5. Preflight dry-run on the gateway

Run `--dry-run` first. It validates the new CA, checks that `server.crt` +
`server.key` match, cover the configured API SAN, and chain to the new CA,
verifies no helper request is running, checks the store/apply/pins locks, and
checks that no transaction, failed rollback (`state.json.restore`), or failed
gateway unit is open — without stopping the API or changing any file:

```sh
NEW_SRV=/root/gw-cutover-v2/server          # set this: staged directory with ca.crt, server.crt, server.key
NEW_PINS=/root/gw-cutover-v2/replacement.pins  # set this: staged file of replacement client pins
sudo panoptikon-gw pki cutover --from "$NEW_SRV" --pins-from "$NEW_PINS" --dry-run
```

If `--dry-run` reports a pending generation, an incomplete/failed rollback
(`state.json.restore`), or a failed gateway unit, resolve that first (confirm
or roll back the pending change, or retry the failed service restore) before
proceeding.

### 6. Execute the scripted cutover on the gateway

```sh
NEW_SRV=/root/gw-cutover-v2/server          # set this: staged directory with ca.crt, server.crt, server.key
NEW_PINS=/root/gw-cutover-v2/replacement.pins  # set this: staged file of replacement client pins
sudo panoptikon-gw pki cutover --from "$NEW_SRV" --pins-from "$NEW_PINS"
```

In one command under exclusion, `pki cutover`:

1. Stops `panoptikon-gw-api.service` and `panoptikon-gw-priv.socket` and
   verifies both are inactive (no new helper requests can be accepted).
2. Verifies zero `panoptikon-gw-priv@*.service` helper instances are running.
3. Takes the store writer lock, the apply lock, and the pins lock
   non-blockingly (canonical order) and re-checks gateway clearness
   (`store.pending`, `state.json.pending`, `state.json.restore`, active ==
   confirmed generation, no failed gateway units or inactive gated services).
4. Writes and read-back-verifies a complete pre-cutover backup under
   `/var/lib/panoptikon-gw/pki-backups/cutover-<UTC timestamp>` before
   modifying any file in `/etc/panoptikon-gw/api`.
5. Atomically replaces `ca.crt`, `server.pem`, `clients.pins.revoked`
   (recording all replaced client keys so stale pin lists cannot re-add them),
   `clients.pins`, and ensures `/var/lib/panoptikon-gw/pins-enforced` exists.
6. Verifies the on-disk TLS config with the API's own loader and starts
   `panoptikon-gw-priv.socket` and `panoptikon-gw-api.service`, verifying the
   API stays active.
7. On **any** failure in steps 5–6, automatically stops the API, restores
   every file atomically from the verified backup (never `rm -rf`), verifies
   the restored config, and restarts the API in its pre-cutover state.

### 7. Switch clients to the new CA and verify

1. On the Controller and every other client, switch `ca.crt`, `client.crt`,
   and `client.key` to the new files staged in step 4.
2. On the Controller (**Settings → Gateway API**), remove the compromised
   server pin from `gateway_api_server_pins` (leaving only the new server
   pin) and save.
3. Verify that Gateway status loads from the Controller and from every other
   client, and that a request presenting a certificate from the old CA fails
   the TLS handshake.

## Planned CA rotation

Follow the same `panoptikon-gw pki cutover` procedure as above, skipping step 1
(`pins-revoke-all`). Because `pki cutover` verifies the replacement CA, server
chain, SAN, and client pins before stopping the API, downtime is limited to
the single atomic swap and API restart.

## Local recovery from a verified cutover backup

`pki cutover` rolls back automatically on any swap or restart error and prints
the verified backup path (`/var/lib/panoptikon-gw/pki-backups/cutover-<UTC timestamp>`).
If you ever need to restore manually (for example, if clients were not ready
for the new CA), restore individual files atomically without deleting
`/etc/panoptikon-gw/api`:

```sh
BACKUP=/var/lib/panoptikon-gw/pki-backups/cutover-20270101T120000.000000000Z  # set this: backup directory printed by cutover
TLS_DIR=/etc/panoptikon-gw/api                                                # set this: gateway API TLS directory

sudo systemctl stop panoptikon-gw-api.service
sudo install -m 0644 -o root -g root "$BACKUP/ca.crt" "$TLS_DIR/ca.crt"
sudo install -m 0640 -o root -g panoptikon-gw-api "$BACKUP/server.pem" "$TLS_DIR/server.pem"
sudo install -m 0644 -o root -g root "$BACKUP/clients.pins" "$TLS_DIR/clients.pins"
if [ -f "$BACKUP/clients.pins.revoked" ]; then
  sudo install -m 0600 -o root -g root "$BACKUP/clients.pins.revoked" "$TLS_DIR/clients.pins.revoked"
fi
sudo systemctl start panoptikon-gw-priv.socket panoptikon-gw-api.service
sudo systemctl is-active panoptikon-gw-api.service
```
