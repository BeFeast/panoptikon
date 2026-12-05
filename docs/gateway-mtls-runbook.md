# Gateway management API: mTLS enrollment, rotation and revocation

Status: **current** for the `panoptikon-gw serve` code in this repository.
Revocation and rotation were checked against the API over real mTLS on loopback
(`gateway/tests/api.rs`, `client_key_pins_rotate_and_revoke_one_key`). The same
steps still have to be run on the isolated Gateway VM (see
[Verification](#verification)). Never rehearse them on a production router.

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
| `server.crt` | `root:root 0644` | at service start | the gateway's server certificate |
| `server.key` | `root:panoptikon-gw-api 0640` (`pki install-server`) | at service start | its key; the API user must be able to read it |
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
pinned`: the first one per CN and key at once, then at most one line per
minute with the number of refusals in between. Changes take effect on the next request, including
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
| Server (`pki issue-server`) | 825 days | the Controller trusts the CA, not the server key (see [Known limitation](#known-limitation-the-controller-trusts-the-ca-not-the-server-key)) |
| Client (`pki issue-client`) | **365 days** (was 825 before #959) | the pin is the revocation mechanism; expiry still bounds a forgotten key, so renewal is a yearly runbook step |

Check an expiry date with `openssl x509 -in client.crt -noout -enddate`. Pass
`--days` to override a default (1..3650).

## Migration from v1.1 (CA + CN only)

Do this once, before any other procedure in this runbook.

1. Deploy the `panoptikon-gw` build that understands pins. With neither file
   present, nothing changes.
2. On the CA host, print the pin of **every** client certificate in use, at
   least the current Controller's: `panoptikon-gw pki pin --cert <dir>/client.crt`.
   Collect the lines in `clients.pins`.
3. Install them on the gateway: `sudo panoptikon-gw pki pins-install --from clients.pins`.
4. Make one Controller request, for example open the Gateway page. Check that
   the journal reports the expected number of pinned keys and that the
   Controller still gets `200`.
5. If the Controller gets `403 client_key_not_pinned`, compare the pin printed
   in step 2 with the certificate the Controller actually uses (its
   `gateway_api_client_cert_path` setting). Fix the list and install it again.

## Enrollment of a new client

**Precondition:** the migration is done. The current Controller's pin must
already be installed. If you install a first pin file that holds only the new
client, the existing Controller is locked out.

1. Issue the certificate into an empty directory on the CA host:

   ```sh
   panoptikon-gw pki issue-client --ca-dir <ca-dir> --out-dir <new-dir> --cn <cn>
   ```

   Every issue generates a new key. The command refuses to overwrite files.
2. Desired state, if needed. Change it on the gateway with `panoptikon-gw
   apply-state`, then confirm. `management` is a protected section and the API
   refuses to change it.
   - A new CN goes into `management.api.allowed_client_cns`.
   - A client on a new host needs that host's LAN address in
     `management.api.controller_ips`. nftables drops every other source.
3. Add the printed pin line to the master `clients.pins` and run
   `pki pins-install`.
4. Copy `client.crt`, `client.key` (mode `0600`) and `ca.crt` to the client.
   On the Controller, point the settings `gateway_api_client_cert_path`,
   `gateway_api_client_key_path` and `gateway_api_ca_cert_path` (Controller
   settings API) at them. The Controller reloads the files when their
   modification time changes.

## Planned renewal or key rotation of a client

This keeps the Controller connected throughout.

1. Issue a new certificate for the **same CN** into a new directory (see
   Enrollment, step 1).
2. **Overlap:** add the new pin, keep the old one, and run `pki pins-install`.
3. Switch the client to the new files. On the Controller, change the three
   `gateway_api_*_path` settings to the new directory in one settings update,
   rather than overwriting the old files one by one: a certificate and key that
   do not match fail.
4. Confirm that the client works with the new key, for example a Gateway page
   loads and `journalctl -u panoptikon-gw-api` shows no `refused CN … not
   pinned` lines.
5. Remove the old pin and run `pki pins-install`. From the next request on, the
   old key is refused, including on connections that are already open.
6. Destroy the old `client.key`.

## Emergency revocation of one client key

Removing a key's pin cuts it off. This needs root on the gateway, but not the CA
key and not a working API session.

1. On the gateway console (or SSH from a trusted host), remove the line of the
   compromised key from the pin list and run `pki pins-install`. If pinning was
   never enabled, install a list with the pins of every **other** key that must
   keep working.

   If the compromised key is the **only** key, or no other key must keep
   working, cut everyone off at once without waiting for a replacement:

   ```sh
   sudo panoptikon-gw pki pins-revoke-all
   ```

   This installs a valid empty pin set and the marker. Every client is refused
   from the next request on, open connections included, and after restarts.
   `serve` still starts. When the replacement exists, `pins-install` its pin
   (step 3) and access returns without a restart.
2. Check that the next request from the revoked key gets
   `403 client_key_not_pinned` (the journal logs `refused CN "<cn>" key
   sha256/…: not pinned`) and that other clients still get `200`.
3. If the revoked key belonged to the Controller, the Controller now gets
   `403` until it has a new key (Gateway pages show the error). Enroll a replacement (new key, same CN) and
   add its pin. If a replacement can be issued at once, install its pin *before*
   you remove the compromised one: the overlap window is then seconds long.
4. If the CN itself must go (a decommissioned client), also remove it from
   `management.api.allowed_client_cns` (and its address from
   `controller_ips`, if no other client uses it) with `panoptikon-gw
   apply-state` on the gateway.
5. Record what happened. If the CA key may be exposed too, continue with
   [CA compromise](#ca-compromise). The pins keep refusing certificates
   minted with the stolen CA key for keys you never pinned.

## Local recovery

Local recovery needs only root on the gateway. The API itself is not involved.
None of these steps turns pinning off. Only
[Leaving pinning](#leaving-pinning) does that.

- **Every client gets `403` and the journal shows `refusing every client`.**
  The reason follows in the same line:
  - pin file missing, unreadable, malformed, not a regular file or too big;
  - removed while pinning was in force.

  Install the master pin list again with `sudo panoptikon-gw pki pins-install
  --from clients.pins`. Requests work again at once. If no copy is at hand,
  rebuild the list from the client certificates (`pki pin --cert`, or the
  `openssl` pipeline above), for example on the Controller host.
- **`panoptikon-gw-api` does not start.** `journalctl -u panoptikon-gw-api`
  names the problem:
  - one of the pin states above;
  - `clients.pins` without the marker;
  - a missing `server.key`, or one the API user cannot read (a root-only
    `0600` key makes the service restart-loop);
  - a `ca.crt` without certificates.

  Fix it, then run `sudo systemctl restart panoptikon-gw-api`:
  - pin cases: `pki pins-install`;
  - server key: `pki install-server`, then check
    `sudo -u panoptikon-gw-api test -r /etc/panoptikon-gw/api/server.key`.
- **The Controller cannot connect at all (TLS error, no HTTP status).** Its
  certificate is not signed by a CA in the gateway's `ca.crt` or has expired.
  Check with `openssl verify -CAfile /etc/panoptikon-gw/api/ca.crt client.crt`.
  A connection from an address outside `controller_ips` times out instead.
- Router configuration changes stay possible from the console with the local
  CLI (`panoptikon-gw apply-state`, `confirm`, `rollback`) while the API is
  down. The API service only manages configuration. It does not forward
  traffic, and restarting it does not touch the data plane.

## Planned CA rotation

Use this only when the old CA key is **not** suspected. Both the gateway
(`ca.crt`) and the Controller (`gateway_api_ca_cert_path`) accept a PEM bundle
with several CAs, so the old and new CA overlap and nothing goes down. During
the overlap the Controller accepts a Gateway server certificate signed by
either CA.

1. Create the new CA with a **distinct CN** in a new directory:

   ```sh
   panoptikon-gw pki init --dir <new-ca-dir> --cn "Panoptikon Gateway API CA <year>"
   ```

2. Build a bundle: `cat <old-ca-dir>/ca.crt <new-ca-dir>/ca.crt > ca-bundle.crt`.
3. Trust both CAs on both sides:
   - Gateway: install `ca-bundle.crt` as `/etc/panoptikon-gw/api/ca.crt`, then
     run `sudo systemctl restart panoptikon-gw-api`. `ca.crt` is only read at
     start.
   - Controller: point `gateway_api_ca_cert_path` at a copy of `ca-bundle.crt`.
4. New server certificate: run `pki issue-server` with the new CA into a new
   directory on the CA host and copy that directory to the gateway. Install it
   and restart the API. The Controller trusts it through the bundle:

   ```sh
   sudo panoptikon-gw pki install-server --from <copied-dir>
   sudo -u panoptikon-gw-api test -r /etc/panoptikon-gw/api/server.key && echo readable
   sudo systemctl restart panoptikon-gw-api
   ```

   `issue-server` writes the key as `0600` for the CA host. `install-server`
   checks that certificate and key match. It installs the key as
   `root:panoptikon-gw-api 0640`, because the unprivileged API service must
   read it: a root-only key makes the service restart-loop. Do not copy
   `server.key` into place by hand. Restart only after the `readable` check
   passes.
   (`issue-server` and `issue-client` put the new CA's `ca.crt` into their
   output directory. Use that file only on clients that no longer need the old
   CA.)
5. New client certificates: rotate every client as in
   [Planned renewal](#planned-renewal-or-key-rotation-of-a-client), issuing
   from the new CA. The pins overlap as usual.
6. Retire the old CA. Install the new CA alone as the gateway's `ca.crt` and
   restart the API. Point the Controller's CA path at the new `ca.crt` alone.
   Remove any remaining old pins.
7. Destroy the old CA key.

## CA compromise

Use this when the CA key may be exposed. Do **not** use the overlapping
procedure above. While the Controller trusts the old CA, anyone holding that key
can mint a Gateway server certificate and impersonate the Gateway to the
Controller (the Controller does not pin the server key, see
[Known limitation](#known-limitation-the-controller-trusts-the-ca-not-the-server-key)).
So the Controller stops calling the Gateway first, and resumes only once it
trusts the new CA alone. The Gateway UI and API proxy on the Controller are
unavailable for the whole procedure.

1. **Suspend Controller → Gateway calls.** As an admin, clear the gateway API
   URL in the Controller settings:

   ```sh
   curl -X PATCH https://<controller>/api/v1/settings \
     -H 'Content-Type: application/json' -b '<admin session cookie>' \
     -d '{"gateway_api_url": ""}'
   ```

   With no URL the Controller makes no Gateway connection: every Gateway route
   answers "not configured". Requests already in flight finish. Note the old
   URL for step 8. The certificate path settings stay as they are.
2. **Confirm that pinning is enabled** on the gateway (`clients.pins.required`
   exists and the journal shows pinned keys). If it is not, enable it first
   ([Migration](#migration-from-v11-ca--cn-only)). Pins refuse client
   certificates minted with the stolen CA for keys you never pinned.
3. On a clean operator machine, create a new CA with a distinct CN (see
   [Planned CA rotation](#planned-ca-rotation), step 1).
4. From the new CA, issue a new gateway server certificate (`pki issue-server`)
   and a new client certificate for every client (`pki issue-client`). Collect
   the new clients' pin lines into a new pin list that holds **only** the new
   keys.
5. On the Controller host, copy the new `client.crt`, `client.key` (`0600`) and
   the new CA's `ca.crt` (new CA only, no bundle) to a new directory.
6. **Gateway cutover**, on the console or over SSH from a trusted host. Copy
   the new CA's `ca.crt`, the server directory from step 4 and the new pin list
   to the gateway, then:

   ```sh
   sudo install -o root -g root -m 0644 <new-ca.crt> /etc/panoptikon-gw/api/ca.crt
   sudo panoptikon-gw pki install-server --from <server-dir>
   sudo -u panoptikon-gw-api test -r /etc/panoptikon-gw/api/server.key && echo readable
   sudo panoptikon-gw pki pins-install --from <new-pins>
   sudo systemctl restart panoptikon-gw-api
   ```

   Restart only after `readable` is printed. Old client keys are now refused
   twice: by the CA and by the pins.
7. **Controller trust switch** (calls still suspended): in one settings update,
   point `gateway_api_client_cert_path`, `gateway_api_client_key_path` and
   `gateway_api_ca_cert_path` at the directory from step 5. From now on the
   Controller trusts only the new CA.
8. **Resume:** set `gateway_api_url` back to the URL noted in step 1. Check that
   a Gateway page loads and that the journal shows no refusals of the new keys.
9. Delete the old CA file, the old client keys and any bundle that contains the
   old CA from every host. Destroy the old CA key.

### Known limitation: the Controller trusts the CA, not the server key

The Controller authenticates the Gateway by the API CA only. It does not pin
the Gateway server key. During a planned CA rotation, any holder of a trusted
CA key could impersonate the Gateway to the Controller. That is why the
CA-compromise procedure suspends Controller → Gateway calls until the old CA
is gone from the Controller. Pinning the Gateway server SPKI on the Controller side is
tracked in [#967](https://git.oklabs.uk/BeFeast/panoptikon/issues/967).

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
| `install-server`: key `0640` with the API group, mismatched pair refused | `install_server_sets_a_key_the_api_user_can_read` | automated |
| Refusal journal lines are rate-limited per CN + key | `refusal_log_is_rate_limited` | automated |
| Same steps against `panoptikon-gw-api` on the isolated Gateway VM, Controller UI connected during the planned rotation | isolated Gateway VM | **pending** (not run by #959) |
| CA-compromise cutover on the isolated Gateway VM | isolated Gateway VM | **pending** |
