# Opening sign-ups

Vuuut Pro is live at https://pro.vuuut.com since 2026-12-27, with sign-ups
closed. The owner decided the same day to open them later. This is what is
still to do, in this order. Tick each step as it is done.

## How it is now

| What | Now |
|---|---|
| Panel | https://pro.vuuut.com, owner sign-in at `/owner/signin` |
| Server | 31.220.20.163, in `/opt/vuuut-pro` (`vuuut`, `vuuut-pro`, data in `vuuut-pro/run`) |
| Services | `vuuut-agent`, `vuuut-panel`, `vuuut-edge`, and `vuuut-site-<id>` for each site |
| Site addresses | `*.sites.vuuut.com`, until the domain for customers is bought |
| Theme demos | `*.demo.vuuut.com`; only Halogen is made so far |
| vuuut.com | A standalone site of its own, run by vuuut-cli. It is reached through `passthrough` in `run/pro.json`: without that entry it is offline |
| Email, payments, off-server backups | Not set up |

## To do

### 1. Email

Nothing is sent yet, not even password resets.

- [ ] **Settings → Email**: enter the mail server and the From address, and
  choose the transport. For Amazon SES or Mailgun see INSTALL.md, "Managed
  email with Amazon SES or Mailgun".
- [ ] Choose who sends the newsletters of customers' sites, on the same page.
- [ ] Try it: reset a password and see that the message arrives.
- [ ] Set `ssl.email` in `run/pro.json`, where Let's Encrypt may write about
  certificates, and restart the services.

### 2. Backups off the server

Until this is done, every backup is on the same disk as the sites.

- [ ] Make a private bucket at Cloudflare R2 and an API token with *Object Read
  & Write* on that bucket only.
- [ ] Connect it under **Backups** in the owner dashboard.
- [ ] Download the *Recovery sheet* and keep it away from the server. Without
  its password nobody can open the copies.
- [ ] Restore one site from a copy. This was only ever tried against a stand-in,
  not with a real bucket.

### 3. Payments with Polar

No real payment has been made yet, so go through the sandbox first.

- [ ] In the Polar sandbox: a recurring product for each plan and period, an
  access token, and a webhook to `https://pro.vuuut.com/webhooks/polar`. The
  rights and events it needs are in INSTALL.md, "Polar billing".
- [ ] Enter the token and the secret under **Settings → Billing**, and the
  product IDs under **Revenue → Plans**.
- [ ] Go through it once: buy, upgrade, buy an extra, cancel, refund.
- [ ] The same for the real Polar organization.
- [ ] Seller's name, address and tax number under **Settings → Invoices**.
- [ ] Read the prices and limits of every plan again. No plan has a traffic
  limit until one is set.

### 4. The domain for customers' sites

Customers' sites do not belong under vuuut.com: they could set cookies for it,
and one bad site would harm its name.

- [ ] Buy the domain and point its wildcard record `*` to 31.220.20.163.
- [ ] Set `subdomainBase` in `run/pro.json` and restart the services. Do this
  before the first customer, and look at the addresses of the sites that exist
  by then.
- [ ] Optional: connect its DNS under **Settings → SSL**, for one certificate
  for all addresses. A new site then has HTTPS at once.

### 5. Before the doors open

- [ ] Make the other theme demos under **Themes**.
- [ ] Publish the eleven documentation pages about Vuuut Pro on vuuut.com. They
  are committed in the theme repository of vuuut.com, not pushed.
- [ ] Repeat the load test on this server. The numbers in INSTALL.md are from a
  laptop.
- [ ] Run `vuuut-pro doctor` on the server, in `run`, and read what it says.

### 6. Open them

- [ ] **Settings → Signup & security → Allow new signups**.
- [ ] Sign up once as a customer, from a private window, and go all the way to
  a finished site.
- [ ] Tick 7.6 in `hosting-panel-plan.md`.

## Left on the server

`/root/old-platform-final-20261227.tgz` (about 390 MB) is the last archive of
the deleted platform at pro.dripthemes.com with its seven sites. Delete it when
the owner says so. dripthemes.com and themespal.com still point to this server.
