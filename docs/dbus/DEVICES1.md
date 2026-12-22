# com.oniimediaworks.rainbow.Devices1

The service behind the Devices page (Lavender Settings, Lilac's settings app, the Devices quick setting). Spec of
record for every client; the introspection XML beside this file is its machine-readable form. Design:
mytop-project/tracker#1012 sections 5.3 (trust), 5.4 (service shape) and 9 (screens). Implementation:
`crates/devices` (bus interface, session state, KDE Connect bridge) and `crates/agent/src/devices_service.rs`
(pairing and the trust store, through the mytop-sync crates).

## Where it runs
- Login session bus, bus name and interface `com.oniimediaworks.rainbow.Devices1`, object
  `/com/oniimediaworks/rainbow/Devices1`.
- Served by `droidtop-agent run` on Linux whenever the login has a session bus. Started by D-Bus activation
  (`packaging/linux/com.oniimediaworks.rainbow.Devices1.service`) or the agent's XDG autostart entry, so OpenRC and
  systemd systems behave the same.
- The name is requested without replacing an owner: if another session's agent owns it (#1004), this one runs
  without the service and says so in its log.

## Properties
Every property emits `org.freedesktop.DBus.Properties.PropertiesChanged` with its name in
`invalidated_properties` (the changed map is empty); clients read values with `Get` or `GetAll`.

| Property | Type | Meaning |
|---|---|---|
| `ThisDevice` | `a{sv}` | `id`, `name`, `kind` (`phone`, `tablet`, `computer`, `handheld`), `fingerprint` (SHA-256 of this device's key, hex; the same as `id`). Kind comes from the chassis in `/etc/machine-info` (`handset` is a phone), or `ONII_RAINBOW_DEVICE_KIND`. |
| `State` | `s` | `loading`, `ready`, `read-failed` (and `disconnected` is what a client shows when the name has no owner). |
| `StateMessage` | `s` | Why the last read failed, in one sentence; empty otherwise. |
| `Paired` | `aa{sv}` | One entry per paired device: `id`, `name`, `kind`, `fingerprint`, `connection` (`connected` if heard from in the last 2 minutes, else `unreachable`), `kdeconnect` (`paired`, `pending`, `not-running`; `only` is reserved for KDE-Connect-only devices), `kdeconnect_id`. Re-read every 30 s and after any change. |
| `Nearby` | `aa{sv}` | Devices offering to pair, looked for every 4 s while a session is at `choose`: `id`, `name`, `kind`, `protocol` (`rainbow`). Empty otherwise. |
| `NetworkAcknowledged` | `b` | The person has seen the network explanation (screen C's first page). |
| `Session` | `a{sv}` | The one pairing session; empty when none. Keys below. |

`Session` keys: `id`; `step`; `address`, `code` and `qr` (the invitation, only at `invite`); `expires` (unix seconds);
`peer` (`a{sv}` as in `Nearby`); `comparison` (only at `compare`); `message` (the new device's name at `success`,
the reason at `ended`); `end` (`expired`, `cancelled`, `rejected`, `mismatch`, `failed`, only at `ended`). Codes, QR
text and comparison codes are cleared as soon as the session leaves the step that shows them.

## Session steps
```
StartPairing ─► choose ─┬─ Invite ─► invite ─┬─(the other device types the code)──────────► success
                        │                    └─(it picks this device: comparing)─► compare ─┐
                        ├─ Select(peer) ─► progress ─► compare ──────────────────────────────┤
                        └─ Join(address, code) ─► progress ─► success | ended                │
compare ─ Accept ─► progress ─► success | ended      compare ─ Reject ─► progress ─► ended (rejected)
any running step ─ Cancel ─► ended (cancelled)       ended | success ─ Retry ─► new session at choose
```
`Invite` shows an invitation and, at the same time, offers this device for code comparison, so the other device
can either type the code (no comparison needed: the temporary code is the secret) or pick this device from its
own list (both screens then compare codes). Whichever happens first wins; the other wait is cancelled.

## Methods
| Method | Notes |
|---|---|
| `Refresh()` | Re-reads the paired list. |
| `Rename(s name)` | 1 to 64 characters. |
| `AcknowledgeNetwork()` | Records that the network explanation was shown. |
| `StartPairing() → s session` | Fails with `NetworkNotAcknowledged` until `AcknowledgeNetwork`. Ends any running session. |
| `Invite(s session)` | At `choose`. |
| `Select(s session, s peer)` | At `choose`; `peer` is a `Nearby` id. |
| `Join(s session, s address, s code)` | At `choose`; both non-empty. |
| `Accept(s session)` | At `compare`. **Trusted callers only.** |
| `Reject(s session)` | At `compare`. Anyone may say no. |
| `Cancel(s session)` | At any running step. |
| `Retry(s session) → s session` | At `ended` or `success`. |
| `Forget(s peer)` | **Trusted callers only.** Removes the device once from the trust store shared with Windowcast, unpairs it in KDE Connect when KDE Connect knows it, and drops its grants. |
| `RetryKdeConnect(s peer)` | Asks KDE Connect to pair with the device again. |
| `GetGrants(s peer) → a{sb}` | `send-apps`, `stream-windows`; unset is `false`. |
| `SetGrant(s peer, s grant, b allowed)` | **Trusted callers only.** |
| `Ring(s peer)`, `SendFile(s peer, s uri)` | Passed to KDE Connect's find-my-device and share plugins. |

Signal `PairingRequested(s session, a{sv} peer)`: a comparison started. The agent's notification for it only opens
the Devices page at the comparison step; nothing is ever accepted from a notification.

## Errors
`com.oniimediaworks.rainbow.Devices1.Error.` + `StaleSession` (wrong id or step), `NotAuthorized`, `NotFound`,
`NetworkNotAcknowledged`, `InvalidArgument`, `Failed` (the pairing or KDE Connect call's own message).

## Who may change trust
`Accept`, `Forget` and `SetGrant` are refused unless the caller's executable, read from the bus's peer credentials
(`/proc/PID/exe`), is one of the settings programs that host the page: `/usr/bin/plasma-settings`,
`/usr/bin/systemsettings`, `/usr/bin/kcmshell6`, `/usr/bin/lavender-settings`, `/usr/lib/lavender/bin/systemsettings`,
`/usr/lib/lavender/bin/lavender-settings`, `/usr/lib/lilac/bin/plasma-settings`. A program replaced on disk since it
started is refused. Refusals are logged with the program's path.

## KDE Connect (one pairing, #1012 5.3 and 5.4)
KDE Connect is driven only through `org.kde.kdeconnect` (`/modules/kdeconnect` `selfId`; per device
`requestPairing`, `acceptPairing`, `unpair`, `isPaired`; `findmyphone.ring`; `share.shareUrl`). After a Rainbow
pairing, each side learns the other's KDE Connect id over the verified channel and asks its own `kdeconnectd` to
pair or accept (`Served::learn_kdeconnect_id`). A KDE Connect failure never undoes a Rainbow pairing; the entry
shows `pending` or `not-running` and `RetryKdeConnect` tries again.

**Not built yet:** the message that carries the KDE Connect ids over the session channel (the agent's protocol,
docs/DESIGN.md section 5). Until it lands, `kdeconnect` stays `pending` and Forget unpairs only what KDE Connect
already knows through this service.

## Logging
Codes, QR text and comparison codes are never logged.
