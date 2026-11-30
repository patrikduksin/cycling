# Runtime connectivity

Firmware starts Wi-Fi without credentials and BLE idle. Saved Wi-Fi
configuration is restored after restart, and VANA restores the saved HRS/CSC peer.
Firmware images contain no credentials or target identifiers.

## Commands

`HELP` lists the commands.

- Requests are at most 256 ASCII bytes, including `CMD` and the request ID.
- SSIDs, passwords and BLE names are UTF-8 bytes encoded as hex, so spaces and
  line breaks cannot break framing. Use `-` for an absent BLE name or address.
- Limits: 32 bytes for SSIDs and names, 8..63 bytes for passwords. WPA2 and WPA3
  personal networks are joined. `WPA3` is a stored preference only: esp-radio
  has no WPA3 threshold, so the station also joins a WPA2-only network of the
  same name.
- BLE addresses use the little-endian byte order returned by `BLE PEERS`.

```text
CMD 1 WIFI SCAN
CMD 2 WIFI
CMD 3 WIFI NETWORKS
CMD 4 WIFI CONFIG WPA2 54657374 70617373776f7264
CMD 5 WIFI
CMD 6 WIFI CONNECT
CMD 7 WIFI
CMD 8 WIFI DISCONNECT
CMD 9 WIFI FORGET
CMD 10 BLE SCAN
CMD 11 BLE
CMD 12 BLE PEERS
CMD 13 BLE SELECT HRS 4379636c696e672053696d -
CMD 14 BLE CONNECT
CMD 15 BLE
CMD 16 BLE DISCONNECT
CMD 17 BLE SELECT CSC 4379636c696e672053696d -
CMD 18 BLE CONNECT
CMD 19 BLE FORGET
```

The Wi-Fi example encodes a test network `Test` with a test password.

## Completion and reconnection

- Mutations return `ACCEPTED`; status then reports `operation=pending`,
  `completed` or `error` with an incrementing `sequence` and a sanitized error
  code. Poll the accepted sequence before the next mutation.
- Selection and configuration save immediately and disconnect the old link. Issue
  `CONNECT` after that operation completes. `CONNECT` also reconnects an existing
  selection; `RECONNECT` is the same bounded operation.
- Wi-Fi connect completion means radio association; `state=4` means DHCP and the
  public HTTP probe also succeeded. The probe requests
  `http://connectivitycheck.gstatic.com/generate_204` over plain HTTP (the
  device has no TLS) and passes only on status 204, so a captive portal's 200 or
  302 fails it. The request carries no identifier and the response has no body. BLE connect completion means the selected
  notification characteristic is subscribed. Connection and notification counters
  show later activity.
- Unexpected link loss keeps connection intent and retries with capped backoff.
  The failed request stays inspectable even if a background retry succeeds.
  Explicit disconnect, selection or configuration change, and forget end that intent.

## Privacy and storage

- Status, help and errors omit passwords, SSIDs and peer identifiers. `NETWORKS`
  and `PEERS` replies contain private names and identifiers; keep them in ignored
  local evidence. Password hex is still a password.
- The settings record has a bounded application area that the shell carries
  through every save without interpreting. VANA stores its training profile and
  saved ANT sensors there. A record with another settings version is refused as
  foreign and kept intact.
  Connectivity writes preserve saved brightness, idle and timezone values, even
  while a harness has changed them temporarily. Unsupported or malformed occupied
  settings still refuse replacement.
- Configuration uses the existing owned settings journal; ride/capture regions and
  vendor storage are untouched. Forget removes the selection from the current
  record, not every historical journal byte.

## Validation

Drive Wi-Fi and BLE with the commands above through `cargo dev terminal`, one
command per call; each returns its reply and the `WIFI` and `BLE` status
commands show completion. Device access and port selection follow the
[C606 skill](../.agents/skills/c606/SKILL.md). Restore the original
configuration afterwards: the device does not export stored credentials.

## What this does not prove

- Scenario generation and host tests do not establish device observations; the
  recipes need the real hardware.
- The virtual backend does not emulate RF behavior or prove a real notification
  subscription.
