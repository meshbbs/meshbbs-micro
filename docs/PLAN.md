# Plan

| | Status |
|---|---|
| Runs on the first Pi Zero in 3 MB | tested on an emulated one |
| Radio on USB or Wi-Fi | tested with a simulated radio |
| Commands added by the owner (plugins) | done |
| Radio over Bluetooth | protocol tested with a fake radio; pairing needs a real one |
| Pictures and status on a Pi's small display | needs the hardware |

## Compared with Supply Drop BBS

Features are taken from its public documentation, never its source: its
license (Apache 2.0 with the Commons Clause) is not compatible with the AGPL.

| Feature | Status |
|---|---|
| Rooms, access levels, read-only and newest-first rooms | done |
| Reading, posting, long messages, search, delete | done |
| Private mail, blocking, profiles, directory | done |
| Approval, guest room, open access, bans, timeouts, audit log | done |
| Room and user management by radio and command line | done |
| USB and TCP radio, reconnecting, scheduled backups | done |
| Restore command, audit archive | next |
| Setup wizard, radio presets, region scope | next |
| Web admin | later, off by default |
| Other transports (Telnet and similar) | later |
| Meshtastic | last, if wanted: it needs a second radio |

Deliberately different:

- Your radio's key is your login, so no password crosses the air.
- The first account is not automatically sysop. On a shared radio channel
  anyone could get there first. The phone starred in the radio's own contacts
  is, or anyone named on the command line.
- `E text` posts at once. Repeats are recognised, so no confirmation is needed.
- Mail alerts are added to replies you asked for instead of being pushed.

## Network observatory

| Milestone | Status |
|---|---|
| Packet parsing, deduplication, storage | done |
| `mesh` reports, English and Polish, CSV and JSON export | done |
| Test on real radios, then 48 hours listening on the Pi | needs hardware |
| Public map: links in use, busiest repeaters, health of the mesh | online at meshbbs.org/map, for boards whose owners join; needs real radios |
| An email when a repeater goes silent | done, on the map |
| Monitoring your own repeater | later, off by default |
| Solar, news, public channel search | later, as plugins |

## The public map

Statistics only: which links are used, which repeaters carry the most traffic,
and how healthy the mesh is. A repeater is shown where its own adverts say it
is. Never messages, never people, never a person's position, and nothing at all
from a board whose owner hasn't joined.
