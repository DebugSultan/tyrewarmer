# Security

TyreWarmer has a service with all the rights on the computer, and every byte of a drive goes through
it. If you find a way to abuse that,
[report it in private](https://github.com/DebugSultan/tyrewarmer/security/advisories/new), not in an
issue. You will get an answer within a week, and your name in the notes of the version that closes
it, if you want.

Only the last version is corrected.

What matters most:

- a user without rights who reads or changes what is on a drive or in the cache, or gets more rights
  through the service, the window or the installation;
- something that reaches the drive from the network: it is served on `127.0.0.1` only, and only to
  the initiator of Windows;
- a wrong copy given back as if it was right, in any way.

An administrator of the computer can already do everything: that is not a hole.

The service connects to nothing outside of the computer. The window does only for the
[anonymous reports](docs/guide.md#anonymous-reports), if the user turns them on or sends a
measurement. If the server that receives them kept or let out more than it says, that is a hole too.
