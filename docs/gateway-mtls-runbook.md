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
3. **Key pin** (once `clients.pins` exists). The SHA-256 of the certificate's
   SubjectPublicKeyInfo is listed under that CN. Otherwise the API answers
   `403 client_key_not_pinned`.

The pin covers the key, not the certificate. A certificate re-issued for a revoked
key stays refused. A certificate minted with a stolen CA key is refused as well,
because its key is not pinned.

Files in the API TLS directory `/etc/panoptikon-gw/api/` on the gateway:

| File | Owner, mode | Read | Purpose |
|---|---|---|---|
| `ca.crt` | `root:root 0644` | at service start | trusted client CA(s); may hold several during CA rotation |
| `server.crt` | `root:root 0644` | at service start | the gateway's server certificate |
| `server.key` | `root:panoptikon-gw-api 0640` | at service start | its key |
| `clients.pins` | `root:root 0644` | on every request | pinned client keys (optional) |

The CA key (`ca.key`) never goes onto the gateway. Keep the CA directory on an
operator machine or on the Controller host, mode `0700`.

### `clients.pins`

```text
# <cn> sha256/<base64 SHA-256 of the SubjectPublicKeyInfo>
panoptikon-controller sha256/q1Yk0o0Q5eMm0V0ar2c0Wq1oSx9aJ6cXyTnFq3n5c0E=
```

- One entry per line. Blank lines and text after `#` are ignored. A CN may have
  several pins, which is how two keys overlap during a rotation.
- **No file:** CA and CN checks only (the v1.1 behaviour). The service logs
  `client keys are not pinned` once.
- **File present:** only pinned keys are accepted. An empty file accepts nobody.
- **Unreadable or malformed file:** every request gets `403` and the journal
  logs `refusing every client: …`. `panoptikon-gw serve` refuses to start with
  such a file.
- The API re-reads the file on every request, including requests on connections
  that are already open. A pin change needs no restart and takes effect on the
  next request.

Print the line for a certificate with either command. Both give the same value.

```sh
panoptikon-gw pki pin --cert client.crt
openssl x509 -in client.crt -pubkey -noout \
  | openssl pkey -pubin -outform der | openssl dgst -sha256 -binary | base64
```

`pki issue-client` also prints the line of the certificate it just wrote.

Always replace the file atomically: write a temporary file in the same
directory, then rename it. A missing file means "not pinned", so a delete
followed by a fresh copy (`rm` then `cp`, or `install` over the old file) opens
a short window where any CA-signed key with an allowed CN is accepted.

```sh
sudo sh -c 'cat > /etc/panoptikon-gw/api/.clients.pins.new' < clients.pins
sudo chmod 0644 /etc/panoptikon-gw/api/.clients.pins.new
sudo mv -f /etc/panoptikon-gw/api/.clients.pins.new /etc/panoptikon-gw/api/clients.pins
sudo journalctl -u panoptikon-gw-api -n 5   # "... loaded: N pinned client key(s)" after the next request
```

## Certificate lifetimes

| Certificate | Default | Why |
|---|---|---|
| CA (`pki init`) | 3650 days | rotated by the procedure below; the key stays offline |
| Server (`pki issue-server`) | 825 days | the Controller pins the CA, not the server key |
| Client (`pki issue-client`) | **365 days** (was 825 before #959) | the pin is the revocation mechanism; expiry still bounds an unpinned or forgotten key, so renewal is a yearly runbook step |

Check an expiry date with `openssl x509 -in client.crt -noout -enddate`. Pass
`--days` to override a default (1..3650).

## Migration from v1.1 (CA + CN only)

1. Deploy the `panoptikon-gw` build that understands `clients.pins`. With no
   file present nothing changes.
2. On the CA host, print the pin of every client certificate in use:
   `panoptikon-gw pki pin --cert <dir>/client.crt`.
3. Install `clients.pins` with those lines (atomically, as above).
4. Make one Controller request, for example open the Gateway page. Check that
   the journal reports the expected number of pinned keys and that the
   Controller still gets `200`.
5. If the Controller gets `403 client_key_not_pinned`, compare the pin printed
   in step 2 with the certificate the Controller actually uses (its
   `gateway_api_client_cert_path` setting).

## Enrollment of a new client

1. Issue the certificate into an empty directory on the CA host:

   ```sh
   panoptikon-gw pki issue-client --ca-dir <ca-dir> --out-dir <new-dir> --cn <cn>
   ```

   Every issue generates a new key. The command refuses to overwrite files.
2. If `<cn>` is new, add it to `management.api.allowed_client_cns` and apply
   the change on the gateway with `panoptikon-gw apply-state`, then confirm it.
   `management` is a protected section: the API refuses to change it.
3. Append the printed pin line to `clients.pins` (atomically).
4. Copy `client.crt`, `client.key` (mode `0600`) and `ca.crt` to the client.
   On the Controller, point the settings `gateway_api_client_cert_path`,
   `gateway_api_client_key_path` and `gateway_api_ca_cert_path` (Controller
   settings API) at them. The Controller reloads the files when their
   modification time changes.

## Planned renewal or key rotation of a client

This keeps the Controller connected throughout.

1. Issue a new certificate for the **same CN** into a new directory (see
   Enrollment, step 1).
2. **Overlap:** add the new pin to `clients.pins` and keep the old one.
3. Switch the client to the new files. On the Controller, change the three
   `gateway_api_*_path` settings to the new directory in one settings update,
   rather than overwriting the old files one by one: a certificate and key that
   do not match fail.
4. Confirm that the client works with the new key, for example a Gateway page
   loads and `journalctl -u panoptikon-gw-api` shows no `refused CN … not
   pinned` lines.
5. Remove the old pin (atomically). From the next request on, the old key is
   refused, including on connections that are already open.
6. Destroy the old `client.key`.

## Emergency revocation of one client key

Removing a key's pin cuts it off. This needs root on the gateway, but not the CA
key and not a working API session.

1. On the gateway console (or SSH from a trusted host), remove the line of the
   compromised key from `clients.pins` and replace the file atomically. If the
   file does not exist yet, create it with the pins of every **other** key that
   must keep working. An empty file locks everyone out.
2. Check that the next request from the revoked key gets
   `403 client_key_not_pinned` (the journal logs `refused CN "<cn>" key
   sha256/…: not pinned`) and that other clients still get `200`.
3. If the revoked key belonged to the Controller, the Controller now gets
   `403` until it has a new key. Enroll a replacement (new key, same CN) and
   add its pin. If a replacement can be issued at once, add its pin *before* you
   remove the compromised one: the overlap window is then seconds long.
4. If the CN itself must go (a decommissioned client), also remove it from
   `management.api.allowed_client_cns` with `panoptikon-gw apply-state` on the
   gateway.
5. Record what happened. If the CA key may be exposed too, continue with
   [CA rotation](#ca-rotation). Until then, the pin file still refuses
   certificates minted with the stolen CA key for keys you never pinned.

## Local recovery

Local recovery needs only root on the gateway. The API itself is not involved.

- **Every client gets `403` and the journal shows `refusing every client`.**
  The pin file is malformed or unreadable. Fix it, or move it away to fall back
  to CA + CN checks: `sudo mv /etc/panoptikon-gw/api/clients.pins /root/clients.pins.bad`.
  Requests work again at once. Put a corrected file back as soon as possible.
- **`panoptikon-gw-api` does not start.** `journalctl -u panoptikon-gw-api`
  names the problem: a malformed pin file, a missing or unreadable
  `server.key`, or a `ca.crt` without certificates. Fix the file, then run
  `sudo systemctl restart panoptikon-gw-api`.
- **The Controller cannot connect at all (TLS error, no HTTP status).** Its
  certificate is not signed by a CA in the gateway's `ca.crt` or has expired.
  Check with `openssl verify -CAfile /etc/panoptikon-gw/api/ca.crt client.crt`.
- Router configuration changes stay possible from the console with the local
  CLI (`panoptikon-gw apply-state`, `confirm`, `rollback`) while the API is
  down. The API service
  only manages configuration: it does not forward traffic, and restarting it
  does not touch the data plane.

## CA rotation

CA rotation is planned work, or an emergency when the CA key may be exposed.
Both the gateway (`ca.crt`) and the Controller (`gateway_api_ca_cert_path`) accept a
PEM bundle with several CAs, so the old and new CA overlap.

1. Create the new CA with a **distinct CN** in a new directory:

   ```sh
   panoptikon-gw pki init --dir <new-ca-dir> --cn "Panoptikon Gateway API CA <year>"
   ```

2. Build a bundle: `cat <old-ca-dir>/ca.crt <new-ca-dir>/ca.crt > ca-bundle.crt`.
3. Trust both CAs on both sides:
   - Gateway: install `ca-bundle.crt` as `/etc/panoptikon-gw/api/ca.crt`, then
     `sudo systemctl restart panoptikon-gw-api`. `ca.crt` is only read at
     start.
   - Controller: point `gateway_api_ca_cert_path` at a copy of `ca-bundle.crt`.
4. New server certificate: run `pki issue-server` with the new CA into a new
   directory, then install its `server.crt` and `server.key` on the gateway and
   restart `panoptikon-gw-api`. The Controller trusts it through the bundle.
   (`issue-server` and `issue-client` put the new CA's `ca.crt` into their
   output directory. Use that file only on clients that no longer need the old
   CA.)
5. New client certificates: rotate every client as in
   [Planned renewal](#planned-renewal-or-key-rotation-of-a-client), issuing
   from the new CA. The pins overlap as usual.
6. Retire the old CA: install the new CA alone as the gateway's `ca.crt` and
   restart the API. Point the Controller's CA path at the new `ca.crt` alone.
   Remove any remaining old pins.
7. Destroy the old CA key.

In an emergency, run steps 1–7 back to back. If an attacker may hold the old CA
key, make sure `clients.pins` exists before step 2. Without it, any certificate
the attacker mints with an allowed CN is accepted until step 6.

## Verification

| Check | Where | State |
|---|---|---|
| Revoked key gets `403` on open and new connections | `gateway/tests/api.rs` (loopback mTLS) | automated |
| A distinct valid client keeps working through rotation and revocation | same test | automated |
| Rotation overlap keeps the Controller key working; old key refused after removal | same test | automated |
| Malformed pin file refuses every client and blocks startup; removing it restores CA + CN | same test, `api::tls` unit tests | automated |
| Same steps against `panoptikon-gw-api` on the isolated Gateway VM, Controller UI connected during the planned rotation | isolated Gateway VM | **pending** (not run by #959) |
