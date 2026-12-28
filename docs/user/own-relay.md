# Your own relay and pairing page

By default, Ortres Connect and HTTPS pairing links use servers run by T3 Tools, Inc.
([network calls](./network-calls.md)). Local network, Tailscale and SSH connections
[added with a pairing code](./remote-access.md) need neither, so most people who want to avoid
those servers need no setup from this page.

## Pairing page

The pairing page is the Ortres web app, hosted as a static site over HTTPS. Its address is set in
two places. Use an origin only, such as `https://pair.example.com`, with no path.

- **Links created in the web and desktop apps** use the address built into the app. Set
  `VITE_HOSTED_APP_URL` in the environment when you build the app and the site. Setting it on a
  running app changes nothing.
- **The server** reads `ORTRES_HOSTED_APP_URL` when it starts. It uses it for the `t3 connect`
  sign-in page, the page that approves an outside agent's sign-in, and the thread links given to
  outside agents.

The mobile app accepts a pairing link from any address when you paste or scan it. Tapping a link
opens the app only for `app.t3.codes`.

## Relay

A relay needs your own [Clerk](https://clerk.com) application and a deployment of
[`infra/relay`](../../infra/relay/README.md#deployment). The
[Connect setup guide](../operations/02_connect-setup.md) lists the settings.

`ORTRES_RELAY_URL` is the relay's HTTPS origin. The server reads it when it starts, and builds
embed it in the app and the bundled server.

The web, desktop and mobile apps built from this repository cannot sign in to Ortres Connect yet,
with your relay or any other. Pointing a build at your relay does not change that.
