# Gateway management API: client key pins (CLI)

Status: **current** for the `panoptikon-gw` code in this repository. Pinning is
**off until an operator enables it**. A gateway without pins keeps the v1.1
behaviour (CA + CN). The steps below were checked against the API over real mTLS
on loopback (`gateway/tests/api.rs`). They still have to be run on the isolated
Gateway VM. Never rehearse them on a production router.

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

Each refused write is recorded in the audit log, the same way as a CN
refusal. The record is written in the background, so a refused request never
waits for, or occupies, the privileged helper. When one key sends more refused
writes than the queue holds for it, the extra ones are counted in one summary
record. Journal lines for refused requests are rate-limited.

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

## The master pin list

The CA host keeps the **master pin list**: one `<cn> sha256/<base64>` line per
client key in use. **Rule: every change to the gateway's pins is made to the
master list too, in the same session.** That covers `pins-install`,
`pins-revoke` and `pins-revoke-all`. `pins-install` replaces the gateway's
file with the list you give it. A stale master list would therefore bring a
revoked key back.

## Enable pins (migration)

1. On the CA host, put the pin line of **every** client key in use into the
   master list, the Controller's first. A list without the Controller's key
   locks the Controller out.
2. Copy the list to the gateway and install it:

   ```sh
   PINS=/root/clients.pins   # set this: copy of the master pin list
   sudo panoptikon-gw pki pins-install --from "$PINS"
   ```

   `pins-install` refuses an empty list, a key listed under two CNs and a file
   over 64 KiB. It replaces `clients.pins` atomically and writes the
   enforcement marker. All commands that change pins take one lock, so
   concurrent changes cannot overwrite each other.
3. Check that a Gateway page in the Controller still loads.

## Add a client

1. On the CA host:

   ```sh
   CA_DIR=/srv/gw-ca                 # set this: the CA directory
   OUT=/srv/gw-ca/clients/backup     # set this: an empty output directory
   CN=panoptikon-backup              # set this: the client CN
   panoptikon-gw pki issue-client --ca-dir "$CA_DIR" --out-dir "$OUT" --cn "$CN"
   ```

   The command prints the pin line of the new key. Add it to the master list.
2. If the CN is new, add it to `management.api.allowed_client_cns`. If the
   client is on a new host, add the host's address to
   `management.api.controller_ips`. Apply both with `panoptikon-gw apply-state`
   on the gateway.
3. Install the updated master list (`pki pins-install`, as above).

To rotate a client key, add the new key's pin first, switch the client to the
new key, then revoke the old pin.

## Revoke one key

```sh
SPKI='sha256/q1Yk0o0Q5eMm0V0ar2c0Wq1oSx9aJ6cXyTnFq3n5c0E='   # set this: pin of the key to revoke
sudo panoptikon-gw pki pins-revoke --spki "$SPKI"
```

This removes every entry with that key, under any CN, effective from the next
request, including on open connections. Then, on the CA host, remove **every**
line with that SPKI from the master list, under any CN (see
[the rule](#the-master-pin-list)):

```sh
SPKI='sha256/q1Yk0o0Q5eMm0V0ar2c0Wq1oSx9aJ6cXyTnFq3n5c0E='   # set this: pin of the revoked key
MASTER=/srv/gw-ca/clients.pins                             # set this: the master pin list
grep -vF -e "$SPKI" "$MASTER" > "$MASTER.new" || true
mv "$MASTER.new" "$MASTER"
! grep -qF -e "$SPKI" "$MASTER" && echo "revoked key gone from the master list"
```

## Revoke all

```sh
sudo panoptikon-gw pki pins-revoke-all
```

Every client key is refused from the next request on, including after
restarts. The API still starts. To recover, enroll a replacement key, update
the master list (drop every revoked key) and run `pki pins-install`. Access
returns without a restart.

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

It writes `server.pem` (`root:panoptikon-gw-api 0640`) with a single rename,
keeps the replaced identity as `server.pem.prev`, and leaves any legacy
`server.crt` and `server.key` in place, so an older binary still starts.

### Going back

Every command below keeps the identity it replaces as
`server.pem.undo`, and each is followed by
`sudo systemctl restart panoptikon-gw-api`.

- Back to the identity the last install replaced (`server.pem.prev` only;
  a second run fails instead of falling back to anything else):

  ```sh
  sudo panoptikon-gw pki install-server --restore-previous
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

If the Controller pins the Gateway server key (`gateway_api_server_pins`), keep
the pins overlapping on every server-key change:

1. Add the new key's pin **before** installing the new identity.
2. Remove the old pin **after** the Controller reads Gateway status with the
   new key.

See [Rotate the Gateway API server key](../gateway/README.md#rotate-the-gateway-api-server-key).
Before any restore, make sure the pin of the key you go back to is still listed.
