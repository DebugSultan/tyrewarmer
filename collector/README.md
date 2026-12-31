# The collector of anonymous reports

It runs at `tyrewarmer.laserpollo.com`, for the program that is in the releases. One that is built
without the address of a collector sends nothing, and does not offer to.

- **Off by default.** Who wants to help turns the reports on in the settings, after seeing exactly
  what is sent, and can turn them off at any time. A measurement can also be sent once, with its own
  button.
- **What is in them** is in [`examples.json`](examples.json), and nothing else is accepted: see
  [`check.js`](check.js). The program has a test on the same file.
- **What is kept** is the report and the day it came. Not the address it came from, nor any code that
  links two reports. Cloudflare sees that address, as anyone who carries the traffic does; here its logs
  are off.
- **Who sends** is the window, with the rights of the user. The service, that has them all, never goes
  out of the computer.

To try it:

    node --test
    npx wrangler d1 execute tyrewarmer-reports --local --file schema.sql
    npx wrangler dev

To put another one online, with your name and the `database_id` that the second command gives in
`wrangler.jsonc`:

    npx wrangler login
    npx wrangler d1 create tyrewarmer-reports --jurisdiction eu
    npx wrangler d1 execute tyrewarmer-reports --remote --file schema.sql
    python3 ../site/build.py https://tyrewarmer.laserpollo.com public
    npx wrangler deploy

The second to last line makes [the site](../site), that has the same address. Then the program is built with `TYREWARMER_COLLECTOR` set to the name of that server.

To read them:

    npx wrangler d1 execute tyrewarmer-reports --remote --command "SELECT * FROM reports"
