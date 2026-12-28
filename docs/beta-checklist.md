# 0.1 test plan

## Before inviting players

- Licence: AGPL-3.0, chosen on 2026-12-28. Its text is in the source and the archives.
- 0.1.0 goes out as a normal release, without a beta before it, for Windows and Linux. Decide when the repository becomes public.
- Review the packages and notices. A push to the beta branch creates a prerelease in the repository. The publishing workflow has been reviewed locally.
- Preview the text with `python tools/notes.py release`. The workflow "Release" is started by hand on `main`.

## Platform coverage for 0.1

The goal is one release with Windows, Linux and PS5 archives. The first two have had local builds and
game tests. The PS5 archive is in the release since 0.1.1, as experimental: its program ran on 14.00, and RecompStore updated a copy made by hand. A fresh setup through it was not tried.
GitHub does not build it. It is built here from the released commit and added to the release, with its line in `SHA256SUMS.txt`.
The [PS5 port plan](ps5-port.md) describes the work. On the final set, run
`python tools/check_release.py DIST VERSION` and check all downloads before publishing.

## Short play test

1. On Deck, start a new pilot at 1280x800. Fight through the streets twice. Note the objective, position, camera direction, cap, first or second visit and time of any slowdown. Try 60 first.
2. Lose, retry, abandon, then win normally. Check the report, save, reopen the profile and start the next mission. Continue past chapter five before claiming campaign support.
3. Try free battle, change audio and control settings and reopen them. Check vibration with a physical controller.
4. On Windows, add the launcher to Steam, restart Steam and launch from the shortcut. Try another GPU or Linux system if available.

If a run stops, keep the exact message. Review the report zip before sharing it. Include a save only if needed to reproduce the problem.

## Imported functions

Instrumented startup with `MECH_MISSING=1` on 2026-12-28. The USA and European runs listed the same slots. Counts refer to slots, including duplicate imports. The game resolves 327 of 491 slots. The remaining 164 are grouped below by purpose. A module name cannot establish reachability, especially for indirect calls or error cleanup.

| Area | Missing slots | Offline risk |
|---|---:|---|
| HTTP, HTTP utilities, TLS, sockets | 16 + 2 + 1 + 23 | Network paths, including possible offline initialization and cleanup |
| NP, NP2, commerce | 29 + 31 + 1 | Mostly service features. Two availability checks and local ID operations need separate review |
| Microphone, voice, AVC2 | 6 + 15 + 11 | Communication features outside 0.1 |
| JPEG, Sail, AV configuration | 7 + 4 + 4 | Check photo export, movie errors and device selection |
| System utilities, user info, GCM, filesystem, fiber, PRX | 1 + 1 + 1 + 1 + 1 + 9 | Potential offline paths including SDATA by descriptor and module loading |

The last two rows alone account for 29 slots. The tutorial route, UNAC test and European 03-1 retreat, defeat and retry ran without an unsupported call. Keep the named stop for unimplemented calls. A successful startup cannot rule out a later stop.
