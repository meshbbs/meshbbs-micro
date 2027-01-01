# MiniBBS

A bulletin board for [MeshCore](https://meshcore.io) radios that a Raspberry Pi
hardly notices: rooms, private mail, search and network statistics in 3 MB of
memory. People use it by messaging it from the MeshCore app they already have.

**[Install it](https://meshbbs.org/#pi)**. It has not been tried with a
real radio yet, only with a simulated one on an emulated Pi Zero.

It is quiet: it transmits only to answer someone, or when the sysop sends
`.AD`.

It has sisters inside the radios themselves: MicroBBS in a repeater and NanoBBS
in a handheld. Both are in
[meshbbs-firmware](https://github.com/meshbbs/meshbbs-firmware).

## Set up on a Raspberry Pi

Prepare the radio as the website describes, and mark your own phone as a
favourite in its contacts. That makes you sysop.

Get `minibbs-armv6` (any Pi) or `minibbs-arm64` (if `uname -m` says aarch64),
and `minibbs.service`, from the
[latest release](https://github.com/meshbbs/meshbbs-micro/releases/latest).

```sh
sudo useradd --system --groups dialout meshbbs
sudo install -m 755 minibbs-armv6 /usr/local/bin/minibbs
sudo cp minibbs.service /etc/systemd/system/
sudo systemctl enable --now minibbs
```

Settings are optional: see [config.example.toml](config.example.toml). They go
in `/etc/meshbbs/config.toml`.

Everything else is one command:

```sh
sudo minibbs help
```

## Radio over Bluetooth

Not tried with a real radio yet. The radio needs MeshCore's Companion
Bluetooth firmware. Pair it once, with the PIN it shows or the one you set:

```sh
bluetoothctl
  scan on                      # wait for the radio's name, note its address
  pair F4:12:FA:01:02:03
  disconnect F4:12:FA:01:02:03
  exit
```

Then set `radio.bluetooth` to that address. Your phone's app can't connect to
the radio while the board is using it.

## Using it

Commands work in any case, with or without a leading `!`.

| | |
|---|---|
| `K` `C 3` | list rooms, enter room 3 |
| `N` `G` | new messages here, or in the next room that has some |
| `F` `R` `S` | read forward, read back, list headers |
| `E text` | post. `E` alone starts a longer message |
| `M` | mail. There, `E bob text` writes to bob |
| `D 12` `SEARCH text` | delete, search |
| `mesh` | network summary. Also `routes hubs hops last links alt repeaters health`, with `1h`, `24h` or `7d` |
| `H` | help, including `H aide` and `H sysop` |

There are no passwords to send over the air: MeshCore proves who sent a
message, so your radio's key is your login. A password is only needed to link
a second device.

## Commands of your own

MiniBBS can answer with any small program, in any language. This one answers
`HELLO`:

```sh
#!/bin/sh
read -r text
echo "Hello $MESHBBS_USER, you said: $text"
```

Save it as `/usr/local/lib/meshbbs/hello`, run `chmod 755` on it, and add it to
`/etc/meshbbs/config.toml`:

```toml
[plugins.hello]
run = "/usr/local/lib/meshbbs/hello"
help = "HELLO <text>"           # what H HELLO answers
level = "user"                  # who may use it: user, aide or sysop
seconds = 10                    # stopped after this long, 30 at most
messages = 3                    # longest answer, in radio messages
per_person = 20                 # answers an hour to one person
per_board = 60                  # and to everybody together
```

- What the person typed is the program's input, as one line. It is never part
  of a command line, but it comes from a stranger, so quote it.
- What the program prints is the answer. `MESHBBS_BYTES` says how much fits; the
  rest is cut off. If it fails or prints nothing, the person is told so.
- `MESHBBS_COMMAND` is the plugin's name in the settings.
- `MESHBBS_USER`, `MESHBBS_LEVEL` and `MESHBBS_LANG` (`en` or `pl`) say who is
  asking. The program starts in a folder of its own, where it can keep files.
- It runs only when someone asks, two at most at the same time, and can't send
  anything unasked. Answers share the airtime limit with everything else.
- It runs as the `meshbbs` user, so it can read everything the board can,
  including mail. Only add programs you trust.

[plugins/weather](plugins/weather) is a real one: `WEATHER Kraków` answers with
today and tomorrow. It needs internet.

### Hurtz

[plugins/chat](plugins/chat) is a chatbot: a radio operator who never came down
from the tower, and has opinions. `HURTZ why is nobody writing to me?`

```toml
[plugins.hurtz]
run = "/usr/local/lib/meshbbs/chat"
also = ["hertz"]
help = "Write anything after it. An AI on the internet answers"
seconds = 25
messages = 1
per_person = 6
per_board = 30
```

Hurtz is only his name until you change it. Write `[plugins.igor]` instead and
restart the board: he answers to `IGOR`, and introduces himself that way.

An answer is always one radio message, sent only to the person who asked. The
text of the question goes to meshbbs.org, where an AI model at Cloudflare answers
it. The name of the person doesn't, and meshbbs.org keeps no questions or
answers. All boards share a daily amount, and when it's used up, he sleeps
until midnight UTC.

Plugins may be under any license. To share one, open a pull request.

## What it keeps

- Room posts and mail are stored unencrypted on the Pi. Whoever runs the BBS
  can read them. Deleting a message really removes it, though older backups
  may still contain it.
- Message text is never logged.
- Network statistics keep routes, signal levels and repeater names. They never
  keep message contents, people's locations, or the routes of private traffic.

## Limits of the network statistics

They show what this one radio hears, not the whole network. The radio can't
report packets longer than 173 bytes, so those are missing. Short repeater IDs
can be shared; a name is shown only when exactly one repeater matches.

## The public map

To put your board on [the public map](https://meshbbs.org/map), with a name for
it and its town:

```sh
sudo minibbs map "Mill Hill" "Kraków"
```

Every hour the board then sends what its radio heard: how many packets, which
repeaters and links they used, and the repeaters' names and places from their
own announcements. Never messages, people or their positions. It shows up after
its third report. The same command with other names changes them.

```sh
sudo minibbs map         # is it there, and exactly what it sends
sudo minibbs map off     # leave, and delete everything there
```

It needs `curl`, which Raspberry Pi OS has. To send it to
[a website of your own](https://github.com/meshbbs/meshbbs-platform), put its
address into the settings, and join again. That also deletes the board from the
map it was on before:

```toml
[map]
url = "https://example.org/api/report"
```

## Development

`cargo test` needs no hardware. `cargo build --release` makes a binary of
about 2 MB. Pushing a tag like `v0.2.0` builds everything and publishes a
release.

For a Pi, with `pip install ziglang cargo-zigbuild`:

```sh
cargo zigbuild --release --target arm-unknown-linux-musleabihf   # any Pi
cargo zigbuild --release --target aarch64-unknown-linux-musl     # 64-bit
```

## License

[AGPL-3.0-or-later](LICENSE). If you run a modified version, you must offer
its users the source: put the address in `bbs.source_url`, and `ABOUT` shows it.

This is an independent project, not part of MeshCore. It shares no code with
Supply Drop BBS, whose documentation inspired the command set.
