# Gateway management API: mTLS enrollment, rotation and revocation

Status: **current** for the `panoptikon-gw serve` code in this repository.
Revocation and rotation were checked against the API over real mTLS on loopback
(`gateway/tests/api.rs`, `client_key_pins_rotate_and_revoke_one_key`). The same
steps still have to be run on the isolated Gateway VM (see
[Verification](#verification)). Never rehearse them on a production router.

The procedures below are **manual**. A scripted, verified CA-compromise
cutover is **planned** in [#977](https://git.oklabs.uk/BeFeast/panoptikon/issues/977).

Shell blocks start with variable assignments marked `# set this`. Replace
those values, and only those, before running a block.

## Trust model

A request to the Gateway API is accepted only when all of these hold:

1. **CA.** The client certificate chains to a CA in `ca.crt` in the API TLS
   directory. Otherwise the TLS handshake fails.
2. **CN.** The certificate subject CN is listed in
   `management.api.allowed_client_cns` of the active desired state. Otherwise
   the API answers `403 client_not_allowed`.
3. **Key pin** (once pinning is enabled). The SHA-256 of the certificate's
   SubjectPublicKeyInfo is listed under that CN in `clients.pins`. Otherwise the
   API answers `403 client_key_not_pinned`.

The client must also connect from an address in `management.api.controller_ips`.
nftables drops anything else before TLS.

The pin covers the key, not the certificate. A certificate re-issued for a revoked
key stays refused. A certificate minted with a stolen CA key is refused as well,
because its key is not pinned.

Files in the API TLS directory `/etc/panoptikon-gw/api/` on the gateway:

| File | Owner, mode | Read | Purpose |
|---|---|---|---|
| `ca.crt` | `root:root 0644` | at service start | trusted client CA(s); may hold several during a planned CA rotation |
| `server.pem` | `root:panoptikon-gw-api 0640` (`pki install-server`) | at service start | server certificate chain and key in one file; the API user must be able to read it |
| `server.crt`, `server.key` | `root:root 0644`, `root:panoptikon-gw-api 0640` | at service start, only without `server.pem` | legacy layout of gateways set up before #959; `pki install-server` replaces it |
| `clients.pins` | `root:root 0644` | checked on every request | pinned client keys |
| `clients.pins.required` | `root:root 0644` | checked on every request | marker: pinning is in force |

The CA key (`ca.key`) never goes onto the gateway. Keep the CA directory on an
operator machine or on the Controller host, mode `0700`.

### `clients.pins`

```text
# <cn> sha256/<base64 SHA-256 of the SubjectPublicKeyInfo>
panoptikon-controller sha256/q1Yk0o0Q5eMm0V0ar2c0Wq1oSx9aJ6cXyTnFq3n5c0E=
```

One entry per line. Blank lines and text after `#` are ignored. A CN may have
several pins: that is how two keys overlap during a rotation. The file must be
a regular file of at most 64 KiB.

Print the line for a certificate with either command. Both give the same value.

```sh
panoptikon-gw pki pin --cert client.crt
openssl x509 -in client.crt -pubkey -noout \
  | openssl pkey -pubin -outform der | openssl dgst -sha256 -binary | base64
```

`pki issue-client` also prints the line of the certificate it just wrote.

### Pinning modes

| State | Result |
|---|---|
| Neither file (never enabled) | CA and CN checks only, the v1.1 behaviour. The journal says `client keys are not pinned`. |
| Marker and a valid `clients.pins` | Only pinned keys are accepted. |
| Marker and an empty pin set (`pki pins-revoke-all`) | **Deny-all:** every client key is refused. `serve` still starts, so a later `pins-install` restores access without a restart. |
| Marker, and `clients.pins` missing, unreadable, malformed, not a regular file or over 64 KiB | **Every client is refused**, also after a restart. `serve` refuses to start. |
| `clients.pins` without the marker | Enforced while the process runs, but `serve` refuses to start like this. Run `pki pins-install`. |
| Pins were in force in this process, then the file disappears | Every client is refused until the pins are reinstalled. Pinning is never left by accident. |

Every refusing state is logged as `refusing every client: <reason>` when it
starts. Refused requests are logged as `refused CN "<cn>" key sha256/…: not
pinned`. The first one per CN and key is logged at once, then at most one line
per minute with the number of refusals in between. Across all clients the
journal gets at most 20 such lines a minute, and the next line reports how
many were dropped. Changes take effect on the next request, including
requests on connections that are already open. No restart is needed. The API
checks the two files with `stat` on each request and reads `clients.pins` again
only when its metadata changes.

### Installing and changing pins

Always go through `pki pins-install` on the gateway. It validates the file,
refuses an empty pin set, replaces `clients.pins` atomically (rename) and writes
the marker on first use. Deny-all goes through its own command,
`pki pins-revoke-all` (see [Emergency revocation](#emergency-revocation-of-one-client-key)).

```sh
sudo panoptikon-gw pki pins-install --from clients.pins     # --tls-dir defaults to /etc/panoptikon-gw/api
sudo journalctl -u panoptikon-gw-api -n 5   # "... loaded: N pinned client key(s)" after the next request
```

Keep the master copy of the pin list on the CA host. To change pins, edit that
copy and install it again.

### Leaving pinning

Leaving pinning is an explicit two-step operator action, and the only way back
to CA + CN checks:

```sh
sudo panoptikon-gw pki pins-disable     # removes clients.pins.required and clients.pins
sudo systemctl restart panoptikon-gw-api
```

Between the two commands the running API refuses every client. Removing
`clients.pins` by hand does **not** leave pinning: it locks every client out.

## Certificate lifetimes

| Certificate | Default | Why |
|---|---|---|
| CA (`pki init`) | 3650 days | rotated by the procedures below; the key stays offline |
| Server (`pki issue-server`) | 825 days | the Controller can also pin the server key (`gateway_api_server_pins`, see [Server key pins on the Controller](#server-key-pins-on-the-controller)) |
| Client (`pki issue-client`) | **365 days** (was 825 before #959) | the pin is the revocation mechanism; expiry still bounds a forgotten key, so renewal is a yearly runbook step |

Check an expiry date with `openssl x509 -in client.crt -noout -enddate`. Pass
`--days` to override a default (1..3650).

## Server key pins on the Controller

The Controller verifies the Gateway server certificate against
`gateway_api_ca_cert_path` and the name in `gateway_api_url`. With
`gateway_api_server_pins` set (Settings → Gateway API, `sha256/<base64>` pins
separated by whitespace), it also requires one of the pinned server keys. See
[Rotate the Gateway API server key](../gateway/README.md#rotate-the-gateway-api-server-key).

Every procedure below that changes the Gateway server key keeps this list
overlapping:

1. **Before** the new server key is installed, set `gateway_api_server_pins` to
   the old and the new pin together.
2. Install the new server identity and check that the Controller reads Gateway
   status.
3. **After** that check, remove the old pin.

If `gateway_api_server_pins` is empty, the Controller checks CA and hostname
only, and these pin steps are skipped. Print the pin of a server certificate
on the CA host:

```sh
CRT=server-dir/server.crt   # set this: the server certificate
openssl x509 -in "$CRT" -pubkey -noout \
  | openssl pkey -pubin -outform der | openssl dgst -sha256 -binary | openssl base64 -A
echo
```

Prefix the output with `sha256/`.

## Migration from v1.1 (CA + CN only)

Do this once, before any other procedure in this runbook.

1. Deploy the `panoptikon-gw` build that understands pins. With neither pin
   file present, nothing changes.
2. On the CA host, print the pin line of **every** client certificate in use,
   at least the current Controller's (`panoptikon-gw pki pin --cert
   client.crt`). Collect the lines in a file, then copy it to the gateway.
3. On the gateway:

   ```sh
   PINS=/root/clients.pins   # set this: the collected pin list
   sudo panoptikon-gw pki pins-install --from "$PINS"
   ```

4. Open a Gateway page in the Controller. It must load, and the journal
   (`sudo journalctl -u panoptikon-gw-api -n 5`) must report the expected
   number of pinned keys. If the Controller gets `403 client_key_not_pinned`,
   compare the pins with the certificate the Controller uses
   (`gateway_api_client_cert_path`), fix the list and install it again.

## Enrollment of a new client

**Precondition:** the migration is done and the current Controller's pin is
installed. A first pin file holding only the new client would lock the
Controller out.

1. On the CA host, issue the certificate into an empty directory. Every issue
   creates a new key.

   ```sh
   CA_DIR=/srv/gw-ca        # set this: the CA directory
   OUT=/srv/gw-new-client   # set this: an empty output directory
   CN=panoptikon-backup     # set this: the client CN
   panoptikon-gw pki issue-client --ca-dir "$CA_DIR" --out-dir "$OUT" --cn "$CN"
   ```

2. If the CN is new, add it to `management.api.allowed_client_cns`. If the
   client runs on a new host, add that host's LAN address to
   `management.api.controller_ips`. nftables drops every other source. Apply
   with `panoptikon-gw apply-state` on the gateway and confirm. `management`
   is a protected section, and the API refuses to change it.
3. Add the printed pin line to the master pin list and install it with
   `pki pins-install` (see [Migration](#migration-from-v11-ca--cn-only), step 3).
4. Copy `client.crt`, `client.key` (`0600`) and `ca.crt` to the client. For
   the Controller, set `gateway_api_client_cert_path`,
   `gateway_api_client_key_path` and `gateway_api_ca_cert_path` in one
   settings update.

## Planned renewal or key rotation of a client

1. Issue a new certificate for the **same CN** (Enrollment, step 1).
2. **Overlap:** add the new pin, keep the old one, and run `pki pins-install`.
3. Point the client at the new files. For the Controller, change the three
   `gateway_api_*_path` settings in one update, because a certificate and key
   that do not match fail.
4. Check that a Gateway page loads and that the journal shows no
   `refused CN … not pinned` line for the new key.
5. Remove the old pin and run `pki pins-install`. The old key is refused from
   the next request on, including on open connections.
6. Destroy the old `client.key`.

## Emergency revocation of one client key

This needs root on the gateway, but not the CA key and not the API.

1. Remove the compromised key's line from the pin list and run
   `pki pins-install`. If pinning was never enabled, install a list with the
   pins of every **other** key that must keep working.
2. If the compromised key is the only key, or nobody may keep access, cut
   everyone off at once:

   ```sh
   sudo panoptikon-gw pki pins-revoke-all
   ```

   This installs a valid empty pin set and the marker. Every client is
   refused, including on open connections and after restarts. `serve` still
   starts. A later `pins-install` of the replacement pin restores access
   without a restart.
3. Check that the revoked key gets `403 client_key_not_pinned`. The journal
   logs `refused CN "<cn>" key sha256/…: not pinned`. Other clients still get
   `200`.
4. Enroll a replacement key for the same CN and install its pin. If you can
   issue it at once, install its pin *before* removing the compromised one.
5. For a decommissioned client, also remove its CN from
   `allowed_client_cns`, and its address from `controller_ips` if no other
   client uses it (`apply-state` on the gateway).
6. If the CA key may be exposed too, continue with
   [CA compromise](#ca-compromise).

## Local recovery

Local recovery needs only root on the gateway. None of these steps turns
pinning off. Only [Leaving pinning](#leaving-pinning) does that.

- **Every client gets `403`, and the journal shows `refusing every client: <reason>`.**
  The pin file is missing, unreadable, malformed, not a regular file or too
  big, or it was removed while pinning was in force. Install the master pin
  list again with `pki pins-install`. Requests work at once. Without a copy,
  rebuild the list from the client certificates (`pki pin --cert`).
- **`panoptikon-gw-api` does not start.** `sudo journalctl -u panoptikon-gw-api`
  names the cause:
  - a pin problem as above, or `clients.pins` without the marker: run
    `pki pins-install`;
  - a missing or mismatched server identity, or a key the API user cannot
    read: run `pki install-server`;
  - a `ca.crt` without certificates: install the CA file again.

  Then run `sudo systemctl restart panoptikon-gw-api`.
- **The Controller cannot connect at all (TLS error, no HTTP status).** Check:
  - whether its client certificate chains to the gateway's `ca.crt`
    (`openssl verify -CAfile /etc/panoptikon-gw/api/ca.crt client.crt`) and
    has not expired;
  - whether the gateway's server key matches one of the Controller's
    `gateway_api_server_pins`.

  A source address outside `controller_ips` times out instead.
- The API service only manages configuration. It does not forward traffic,
  and stopping or restarting it does not touch the data plane. Router changes
  stay possible from the console (`panoptikon-gw apply-state`, `confirm`,
  `rollback`).

## Installing a server identity

`pki install-server` reads `server.crt` and `server.key` from a directory
once. It checks that they match, rebuilds the PEM from the parsed chain and
the checked key, and loads the result back with the API's own loader. It then
writes everything to `server.pem` (`root:panoptikon-gw-api 0640`) with a
single rename. A crash leaves the old or the new identity, never a mix.
`issue-server` writes the key as `0600` for the CA host. Never copy key files
into place by hand: a root-only key makes the API restart-loop.

```sh
SRV=/root/gw-server-new   # set this: directory with server.crt and server.key
sudo panoptikon-gw pki install-server --from "$SRV"
sudo runuser -u panoptikon-gw-api -- test -r /etc/panoptikon-gw/api/server.pem
sudo systemctl restart panoptikon-gw-api
sudo systemctl is-active panoptikon-gw-api
```

Run the commands one at a time. Do not restart if `install-server` or the
read check fails.

## Server certificate renewal

1. On the CA host, run `pki issue-server` into a new directory and print the
   new server pin ([Server key pins on the Controller](#server-key-pins-on-the-controller)).
2. In the Controller, set `gateway_api_server_pins` to the old and the new pin.
3. Copy the directory to the gateway and
   [install the server identity](#installing-a-server-identity).
4. Check that a Gateway page loads, then remove the old pin from
   `gateway_api_server_pins`.

## Planned CA rotation

Use this only when the old CA key is **not** suspected. Both the gateway
`ca.crt` and the Controller's `gateway_api_ca_cert_path` accept a PEM bundle,
so the old and the new CA overlap and nothing goes down.

1. On the CA host, create the new CA with a **distinct CN**
   (`pki init --dir <new dir> --cn "Panoptikon Gateway API CA 2027"`). Build a
   bundle: the old `ca.crt` followed by the new one.
2. Trust both CAs:
   - On the gateway, install the bundle as `/etc/panoptikon-gw/api/ca.crt`
     (`sudo install -o root -g root -m 0644 ca-bundle.crt /etc/panoptikon-gw/api/ca.crt`),
     then run `sudo systemctl restart panoptikon-gw-api`.
   - In the Controller, point `gateway_api_ca_cert_path` at a copy of the
     bundle.
3. Renew the server certificate from the new CA, as in
   [Server certificate renewal](#server-certificate-renewal), including the
   server-pin overlap.
4. Rotate every client with a certificate from the new CA, as in
   [Planned renewal](#planned-renewal-or-key-rotation-of-a-client).
5. Retire the old CA:
   - install the new `ca.crt` alone on the gateway and restart the API;
   - point the Controller's CA path at the new `ca.crt` alone;
   - remove any old client pins and the old server pin.
6. Destroy the old CA key.

## CA compromise

Use this when the CA key may be exposed. The old CA leaves both trust stores
in one manual cutover. The Gateway pages in the Controller are unavailable
from step 4 to step 7.

**Before you start**, while the Controller still reaches the Gateway:

1. In the Gateway pages of the Controller, make sure no change waits for
   confirmation. Confirm it or roll it back. Check that pinning is enabled
   (`clients.pins.required` exists on the gateway). If it is not, do the
   [Migration](#migration-from-v11-ca--cn-only) first.
2. On a clean machine, create a new CA with a distinct CN. From it, issue:
   - a new server certificate, and print its server pin;
   - a new client certificate for every client, collected in a new pin list
     that holds **only** the new keys.

   Copy the server directory, the new `ca.crt` and the pin list to the
   gateway. Copy the Controller's new `client.crt`, `client.key` and the new
   `ca.crt` (alone, no bundle) to a new directory on the Controller host.
3. In the Controller, set `gateway_api_server_pins` to the old and the new
   server pin. This only adds the new key and changes nothing yet.

**Cutover**

4. **Suspend the Controller.** In Settings → Gateway API, note the URL, clear
   `gateway_api_url` and save. Reload the settings and check that the URL is
   empty. From now on the Controller makes no Gateway call. Do not use its
   Gateway pages until step 7.
5. **On the gateway**, keep a copy of the current API directory, stop the API
   and install the new material:

   ```sh
   NEW_CA=/root/new-ca.crt         # set this: the new CA certificate alone
   NEW_SRV=/root/gw-server-new     # set this: directory with the new server.crt and server.key
   NEW_PINS=/root/new-clients.pins # set this: pin list of the new client keys only
   BACKUP=/root/gw-api-backup-$(date +%Y%m%d%H%M%S)
   sudo cp -a /etc/panoptikon-gw/api "$BACKUP"
   sudo systemctl stop panoptikon-gw-api
   sudo install -o root -g root -m 0644 "$NEW_CA" /etc/panoptikon-gw/api/ca.crt
   sudo panoptikon-gw pki install-server --from "$NEW_SRV"
   sudo panoptikon-gw pki pins-install --from "$NEW_PINS"
   sudo runuser -u panoptikon-gw-api -- test -r /etc/panoptikon-gw/api/server.pem
   sudo systemctl start panoptikon-gw-api
   sudo systemctl is-active panoptikon-gw-api
   echo "backup: $BACKUP"
   ```

   Run the lines one at a time and check each result. If any line fails, go
   to [If any step fails](#if-any-step-fails).
6. **Re-point the Controller.** In one settings update, set
   `gateway_api_client_cert_path`, `gateway_api_client_key_path` and
   `gateway_api_ca_cert_path` to the new directory from step 2, and restore
   `gateway_api_url`. From now on the Controller trusts only the new CA.
7. Open a Gateway page. It must load. The gateway journal must show no
   refusal of the new keys. Then remove the old server pin from
   `gateway_api_server_pins`.
8. Delete the old CA file, the old client keys, every bundle containing the
   old CA, and the backup from step 5. Destroy the old CA key.

### If any step fails

The goal is a known state: the API runs with the complete old material, or
with the complete new material, never a mix.

- **Step 5 failed** (install, read check or start): restore the copy and start
  the API with the old material.

  ```sh
  BACKUP=/root/gw-api-backup-20270101120000   # set this: the path printed or created in step 5
  sudo systemctl stop panoptikon-gw-api
  sudo rm -rf /etc/panoptikon-gw/api
  sudo cp -a "$BACKUP" /etc/panoptikon-gw/api
  sudo systemctl start panoptikon-gw-api
  sudo systemctl is-active panoptikon-gw-api
  ```

  Then restore `gateway_api_url` in the Controller, without changing the
  paths. The Controller is back on the old CA, with both server pins listed.
  Fix the cause and start again at step 4. The old CA is still trusted
  until the cutover succeeds.
- **Step 6 or 7 failed** (the Controller cannot read status with the new
  files): the gateway already runs the new material. Check the three paths
  and `gateway_api_server_pins` against the files from step 2, and the
  journal on the gateway (`sudo journalctl -u panoptikon-gw-api -n 20`).
  Do not restore the old gateway material unless you also put the Controller
  back on its old paths.
- **The API does not start at all:** see [Local recovery](#local-recovery).

## Verification

| Check | Where | State |
|---|---|---|
| Revoked key gets `403` on open and new connections | `gateway/tests/api.rs` (loopback mTLS) | automated |
| A distinct valid client keeps working through rotation and revocation | same test | automated |
| Rotation overlap keeps the Controller key working; old key refused after removal | same test | automated |
| Malformed pin file refuses every client and blocks startup | same test, `api::tls` unit tests | automated |
| Pin file removed after pinning took effect: every client refused, also after a restart; reinstall recovers; only `pins-disable` + restart returns to CA + CN | same test, `marker_keeps_pinning_across_restarts_until_disabled`, `pins_follow_the_file_and_never_fall_back` | automated |
| FIFO or oversized pin file fails closed without blocking | `special_and_oversized_files_fail_closed` | automated |
| Deny-all: the last key is refused on its open connection and after a restart, startup succeeds, the replacement pin restores access without a restart | `revoke_all_cuts_off_the_last_key_until_a_replacement_is_pinned`, `revoke_all_is_a_valid_deny_all_state` | automated |
| `install-server`: one `server.pem` (`0640`, API group), mismatched pair refused, legacy files still load, stale key block dropped, interrupted install leaves the old pair | `install_server_switches_one_file_readable_by_the_api_user`, `install_server_ignores_a_stale_key_in_the_certificate_file`, `interrupted_install_leaves_a_consistent_pair` | automated |
| Refusal journal lines are rate-limited per CN + key and globally; inactive pairs are evicted first; a dropped line is retried and new pairs have priority | `refusal_log_is_rate_limited`, `refusal_log_has_a_global_limit_and_evicts_inactive_pairs`, `refusal_dropped_by_the_budget_is_retried_and_firsts_have_priority` | automated |
| The procedures above on the isolated Gateway VM, with the Controller connected | isolated Gateway VM | **pending** |
| Scripted, verified CA-compromise cutover | [#977](https://git.oklabs.uk/BeFeast/panoptikon/issues/977) | **planned** |
