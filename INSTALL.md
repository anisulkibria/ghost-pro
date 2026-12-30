# Installing vuuut-pro on another machine

vuuut-pro is the managed-hosting control plane: it sells plans, provisions
sites, and runs each customer's site as a child process behind one edge proxy.
This guide takes you from a `git clone` to a platform you can sign into.

If you have cloned the repository and `./run.sh start` did nothing useful,
[Step 3](#step-3--start-the-platform) is the part you want.

---

## Why there are two repositories

vuuut-pro does not contain a CMS. It *runs* one — Vuuut — once per
customer site, and it needs two things from that checkout:

| What | Where it comes from | Used for |
|---|---|---|
| The `vuuut` binary | `vuuut/target/release/vuuut` | Every tenant site is one of these processes |
| The starting themes | `vuuut/content/themes` | Copied into each new site when it is created |

So **install Vuuut first**. A vuuut-pro with no Vuuut beside it will
start, serve its dashboard, and then fail to provision the first site.

---

## What is not in the repository

Two large directories are deliberately not committed, which is why a fresh
clone is small and why it needs one setup step:

| Directory | Size here | What it is | How you get it back |
|---|---|---|---|
| `target/` | ~10 GB | Rust build output | `cargo build --release` |
| `run/` | grows with your sites | Deployment directory: the control-plane database, one directory per customer site, certificates, backups, logs, and your local `pro.json` | `./run.sh init`, or automatically on `./run.sh start` |

Nothing in either is authored by hand, so nothing is lost by leaving them out.
This mirrors Vuuut, which commits its themes and `routes.yaml` but not
`content/data`, `content/images` or `target/`.

> **A clone is an empty platform, not a copy of this one.** It starts with no
> customers, no sites and no operator login. To move an existing platform with
> its sites intact, see [Moving an existing platform](#moving-an-existing-platform).

---

## Before you start

Rust, and a C linker to produce a binary:

```bash
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
```

On macOS, `xcode-select --install`; on Debian or Ubuntu,
`sudo apt install build-essential`. Nothing else — no Node, no database
server, no system OpenSSL.

---

## Step 1 — Clone both repositories side by side

The directory names and the layout both matter: side-by-side is the layout
vuuut-pro looks for, so this is the version that needs no configuration.

```bash
mkdir -p ~/Vuuut && cd ~/Vuuut
git clone https://github.com/anisulkibria/rust-ghost.git vuuut
git clone https://github.com/anisulkibria/ghost-pro.git  vuuut-pro
```

You should end up with:

```
~/Vuuut
├── vuuut           the CMS — one process per customer site
└── vuuut-pro       the platform — this repository
```

Any of `vuuut`, `ghost-rust` or `rust-ghost` is recognised, in either case,
as a sibling of `vuuut-pro` or up to three levels further out. Somewhere else
entirely is fine too — [Step 3](#step-3--start-the-platform) says how to point
at it.

You are not locked in by that choice. `pro.json` records where the checkout
was when `setup` ran, and the platform treats that record as a hint: if the
path no longer resolves — the directory was renamed, the pair was cloned onto
another machine under different names, the deployment directory was copied to
a new host — it searches again and runs from what it finds, saying so once in
the log and in `doctor`. Nothing has to be re-run by hand after a move.

## Step 2 — Build both

```bash
cd ~/Vuuut/vuuut && cargo build --release
cd ~/Vuuut/vuuut-pro  && cargo build --release
```

The first build of each takes a few minutes and is most of the time this
guide costs. Confirm both binaries exist before continuing:

```bash
ls -l ~/Vuuut/vuuut/target/release/vuuut ~/Vuuut/vuuut-pro/target/release/vuuut-pro
```

`./run.sh start` also builds a missing CMS binary when `paths.vuuutBinary`
points to `target/release/vuuut` inside a local Vuuut checkout. A missing custom
binary path is reported before the platform is launched. Startup failures show
only output from the current launch; older errors remain in `run/server.log`.

Stop the platform with `./run.sh stop` before moving or renaming its directory,
then start it from the new location. If the Vuuut checkout is not next to this one, say where it is in a private `.env` beside `run.sh` (`VUUUT_DIR=/path/to/vuuut`; see `.env.example`) — `run.sh` loads it and passes the paths to the platform, so neither `pro.json` nor anything in the tree needs editing after a move. A running SQLite connection pool retains
its old absolute database path, so moving its directory while it is running can
produce `unable to open database file` until it is restarted.

## Step 3 — Start the platform

```bash
cd ~/Vuuut/vuuut-pro
./run.sh start
```

On a fresh clone there is no `run/`, so the script creates it and writes a
local-development `pro.json` before starting — printing what it found:

```
no pro.json in /Users/you/Vuuut/vuuut-pro/run — writing one for local development…

Wrote /Users/you/Vuuut/vuuut-pro/run/pro.json

Found a Vuuut checkout at ../../vuuut (relative to this directory,
so this config stays valid on other machines).

started (pid 12345)
  dashboard  http://localhost:8080/dashboard
  owner      http://localhost:8080/owner/dashboard
  log        /Users/you/Vuuut/vuuut-pro/run/server.log
```

Run `./run.sh init` instead if you would rather read the config over before
anything starts with it. Both are safe to run twice: an existing `pro.json` is
never overwritten.

> **"No Vuuut checkout found nearby"** means the two repositories are not
> in a layout it recognises. The platform will still start; edit the two paths
> in `run/pro.json` to point at your checkout, then `./run.sh restart`. See
> [The config file](#the-config-file).

## Step 4 — Create an operator login

There is no self-service way in — an open "become the owner" page on a fresh
install is a race anybody on the internet can win — so the first login is made
on the command line:

```bash
./run.sh staff --email you@example.com --name "Your Name"
```

Sign in at **http://localhost:8080/owner/signin**. The owner dashboard is at
**http://localhost:8080/owner/dashboard**. Old `/console` links redirect to `/owner`.

The platform is served on `localhost`; tenant sites use `*.localhost`.
For an existing local deployment, set `url` in `run/pro.json` and any `PRO_URL`
override in `.env` to `http://localhost:8080`, then run `./run.sh restart`.
For a browser that cannot resolve a tenant hostname, add that tenant explicitly:

```
127.0.0.1 acme.localhost
```

## Step 5 — Check it over

```bash
./run.sh doctor
```

This is the platform's own preflight — config, CMS binary, themes, database,
ports, mail, billing — run against the deployment directory as it stands:

```
  ✓ config             loaded for development mode
  ✓ vuuut binary       found
  ✓ themes             2 available in .../vuuut/content/themes
  ✓ data directory     writable
  ✓ database           open and migrated
  ✓ operator login     1 configured
  ✓ billing            no provider — sites work, nothing is charged
  ✗ mail               mail.transport is "log", so messages are written to the
                       platform log instead of being sent. Customers receive no
                       email — set this in the console.
  ✓ edge port          0.0.0.0:8080 is free
```

On a local install, `mail` is the only expected complaint: with no SMTP server
configured, mail is written to the log instead of sent — including the
confirmation link a new account needs, so a signup can still be walked end to
end on a machine with no mail server. Billing reporting "no provider" is also
fine — sites work, nothing is charged. Set both in the console when you need
them.

Mail counts as configured only when **Transport** is SMTP and both **SMTP
host** and **From address** are filled in. A half-filled SMTP setup is
reported here by the field it is missing, rather than passing this check and
then failing on every send.

Two checks are worth stopping for:

- **`✗ vuuut binary`** — Vuuut is not built, or the path is wrong.
  Re-run [Step 2](#step-2--build-both), or fix `paths.vuuutBinary`.
- **`✗ themes`** — `paths.themeSource` points at a directory that is not
  there. New sites would be created with no theme installed.

## Step 6 — Create a site

In the console, or through the customer-facing signup at
`http://localhost:8080`. The first site takes a moment: the platform
creates its directory, copies the themes in, starts a `vuuut` process on a
loopback port and proxies to it. Watch it happen with:

```bash
./run.sh log        # the platform's own log
./run.sh tenants    # the sites currently running
```

A site at slug `acme` is then served at **http://acme.localhost:8080**.

---

## The config file

`run/pro.json`, read from the deployment directory. It is not in the
repository — it is per-machine, and on a real platform it holds credentials.
`./run.sh init` writes this:

```json
{
  "url": "http://localhost:8080",
  "subdomainBase": "localhost",
  "paths": {
    "dataDir": "data",
    "vuuutBinary": "../../vuuut/target/release/vuuut",
    "themeSource": "../../vuuut/content/themes"
  },
  "ssl": { "enabled": false },
  "billing": { "provider": "none" },
  "mail": { "transport": "log" }
}
```

The paths are **relative to the deployment directory** (`run/`), and that is
the point: this config is valid on every machine where the two checkouts sit
side by side, where an absolute path is valid on exactly one. Absolute paths
still work if you prefer them, or if your checkout is somewhere unrelated:

```json
"vuuutBinary": "/opt/vuuut/target/release/vuuut",
"themeSource": "/opt/vuuut/content/themes"
```

`dataDir` is resolved the same way, so the default `"data"` means
`run/data`. Point it at another disk when sites outgrow this one.

Every value can also be set from the environment, with `__` to nest —
`PRO_SERVER__PORT=9000`, `PRO_BILLING__PROVIDER=stripe`. The environment wins
over the file, which is what makes one checkout serve both a development and a
production deployment.

### Polar billing

1. In the Polar organization, create a recurring product for each plan and
   billing interval you sell. In **Owner → Revenue → Plans**, open each plan and
   put the product UUID in **Product ID at Polar**. The config-file equivalent is
   `plans[].priceIds.polar`.
2. Create a Polar organization access token with `checkouts:write`,
   `customer_sessions:write`, `subscriptions:write`, `discounts:write` (coupons),
   and `orders:read`, `orders:write` and `customers:read` (invoices, and themes
   bought in the shop). In
   **Owner → Settings → Billing**, expand **Polar** under **Payment processor
   credentials**. Enter the token, set the environment, and enter the signing
   secret for `POST /webhooks/polar`. Subscribe the
   endpoint to `subscription.created` and `subscription.updated`.
   Add `order.paid` and `order.refunded` as well: they are what the payments
   and refunds on a customer's page come from.
3. In **Owner → Settings → Billing**, select **Polar** as the active provider.
   For file or environment configuration use `billing.provider` and
   `billing.polar.{accessToken,webhookSecret,sandbox}`, or
   `PRO_BILLING__PROVIDER`, `PRO_BILLING__POLAR__ACCESS_TOKEN`,
   `PRO_BILLING__POLAR__WEBHOOK_SECRET`, and `PRO_BILLING__POLAR__SANDBOX`.
4. Use a separate Polar sandbox organization, token, and product IDs for local
   testing. With the CLI signed into the sandbox, run
   `polar webhook listen 8080/webhooks/polar` and use the secret from
   `polar webhook listen --print-secret` in the local configuration.

For a deployment switching from Lemon Squeezy, replace the old
`billing.provider` value in your config file or environment before upgrading.
The database migration clears the retired credentials and switches any saved
provider selection from Lemon Squeezy to Polar. Historical subscriptions
retain their original provider and IDs. Coordinate existing renewals and
saved payment methods with Polar before moving paying customers.
See [Polar's migration guide](https://polar.sh/docs/migrate-lemon-squeezy).

### Domain Connect

Customers can find their DNS provider and see manual setup instructions on
their domain’s page. To enable automatic approval, deploy the dashboard at a
public HTTPS URL and use a publicly delegated domain you control for the
provider ID and signing key. The [bundled templates](./domain-connect) use
`vuuut.com`. To change it, update the filenames, `providerId`,
`syncPubKeyDomain`, and `syncRedirectDomain` in the templates, then set the
same provider ID in `pro.json`.

Generate a private signing key in the deployment directory and export its
public key as base64.

```bash
(umask 077 && openssl genpkey -algorithm RSA -pkeyopt rsa_keygen_bits:2048 -out domain-connect.pem)
openssl pkey -in domain-connect.pem -pubout -outform DER | openssl base64 -A | fold -w 200
```

Publish each line as a separate TXT record at
`_dcpubkeyv1.domainconnect.vuuut.com` for the bundled templates. Set the
values to `p=1,a=RS256,d=<first line>`, `p=2,a=RS256,d=<second line>`,
continuing in order. Keep the private key in the deployment directory.

Add the following to `pro.json`. Update `providerId` and `keyId` if you use
a different template identifier or signing key label.

```json
"domainConnect": {
  "providerId": "vuuut.com",
  "privateKeyFile": "domain-connect.pem",
  "keyId": "_dcpubkeyv1"
}
```

The subdomain template uses `subdomainBase` as the CNAME target. Root-domain
templates use `publicAddresses` with one address per configured IP family.

1. Run `dc-template-linter -cloudflare -tolerate info domain-connect/*.json`.
   Test the records with sample values in the online editor and copy the test
   links. The template adds `vuuut-pro-verify=` to the `ownership` input.
   [Domain Connect submission guide](https://github.com/Domain-Connect/Templates#submitting-a-pull-request)
2. Put the templates in the root of a fork of the registry. Open a pull
   request using its PR template and include the editor test links.
   [Domain Connect template registry](https://github.com/Domain-Connect/Templates)
3. After the PR merges, email `domain-connect@cloudflare.com` with the
   merged template links, the signing key TXT hostname, and a logo. Request
   **DNS only** as the default proxy status so Vuuut Pro can verify the
   routing records. You can include a Cloudflare account ID for a test rollout.
   [Cloudflare onboarding instructions](https://developers.cloudflare.com/dns/reference/domain-connect/)

Once Cloudflare publishes the matching template, **Connect automatically**
offers **Continue to Cloudflare** on eligible domain pages.

### Changing the defaults `init` writes

```bash
PRO_URL=http://pro.test:8080 PRO_SUBDOMAIN_BASE=test ./run.sh init
```

### Two deployments on one machine

`PRO_DIR` is the deployment directory, and everything — config, database,
sites, pidfile, log — lives inside it, so two are independent:

```bash
PRO_DIR=$PWD/run-staging PRO_SERVER__PORT=8099 ./run.sh start
```

---

## Moving an existing platform

A clone gives you an empty platform. To move one *with its customers and
sites*, copy the deployment directory — one directory per tenant is the
storage design, so a move is one copy:

1. Stop the platform on the old machine, so every site closes its database
   cleanly. A copy taken while they are running can catch a half-written one.

   ```bash
   ./run.sh stop
   ```

2. Copy `run/data` across:

   ```bash
   rsync -a ~/Vuuut/vuuut-pro/run/data/ newmachine:~/Vuuut/vuuut-pro/run/data/
   ```

   This includes `data/secrets/credentials.key`. **Never leave it behind.** It
   encrypts the payment keys, mail passwords, DNS tokens and the private keys
   of certificates in the database, and it is what the platform and its sites
   recognise each other by. Without it, all of those have to be entered again.

3. On the new machine, follow Steps 1–3 above. `init` writes a fresh
   `pro.json` and leaves the copied `data/` alone. Then set `url` and
   `subdomainBase` to whatever the new machine answers on — the sites' own
   addresses are derived from them.

4. `./run.sh doctor`, then `./run.sh start`.

Your operator login came across with the database, so Step 4 is not needed
again.

---

## Production

The local install above is plain HTTP on a hostname that needs no DNS. A real
platform differs in four ways:

```bash
cd ~/Vuuut/vuuut-pro
mkdir -p run
(cd run && ../target/release/vuuut-pro setup --force \
    --url https://pro.example.com \
    --subdomain-base sites.example.com \
    --vuuut-binary ../../vuuut/target/release/vuuut \
    --theme-source ../../vuuut/content/themes \
    --ssl --email you@example.com)
```

`--force` overwrites an existing `pro.json`; run interactively it asks before
it does. Leave off any flag and it prompts for that value instead.

1. **DNS.** `pro.example.com` for the platform, and a wildcard
   `*.sites.example.com` for customer sites — every new site has to be
   reachable without a DNS change. Keep the two zones separate so no customer
   slug can collide with a platform route.
2. **TLS.** `--ssl` gets certificates from Let's Encrypt for the platform and
   for every site, including customer domains: one certificate for each
   address (see [Certificates](#certificates)). Add `--staging` while testing:
   Let's Encrypt rate-limits failures on the real CA. `ssl.email` is where
   renewal warnings go, so set it.
3. **Port 443.** Binding below 1024 needs privileges:
   `sudo setcap 'cap_net_bind_service=+ep' target/release/vuuut-pro`.
   Open 80 and 443 on the firewall. Domains are proved on 443 first, and on 80
   when that does not work.
4. **`publicAddresses`.** The IPs customers point an `A`/`AAAA` record at when
   they attach their own domain, and what the platform's DNS check compares
   against. It cannot reliably detect these itself behind NAT or a load
   balancer, so set them.

Then `./run.sh doctor` — it checks each of these and names what is missing —
followed by `./run.sh staff` for the first login, and the console's Plans and
Mail screens, which `doctor` will keep complaining about until they are set.

On the Mail screen, **From address** is as necessary as the host and the
credentials, and some providers accept only one specific value for it: Gmail,
for instance, rejects any From address other than the account that
authenticated. If a send fails, the reason is in the platform log — the
platform never reports an email as sent when it was not.

**Behind another proxy.** When something in front ends HTTPS, set
`ssl.behindProxy` to `true` in `pro.json`, and only then: visitors could give a
false address otherwise. A proxy on this machine or its private network is
recognised. Name the ranges of one elsewhere, such as Cloudflare's, in
`ssl.proxies`, or every visitor seems to come from it:

```json
"ssl": { "behindProxy": true, "proxies": ["173.245.48.0/20"] }
```

### On a real server: three services

`run.sh` and `vuuut-pro serve` run everything as one program, which is right on
a computer of your own. On a server with systemd use the installer instead:

```bash
cargo build --release
sudo deploy/install.sh --run "$PWD/run"
```

It makes three services out of the same program:

| Service | What it does | Runs as |
|---|---|---|
| `vuuut-edge` | The public ports, certificates, the way to each site | `vuuut` |
| `vuuut-panel` | Both dashboards, sign-in, payments | `vuuut` |
| `vuuut-agent` | Starts the sites; backups, updates and all work on their files | root |

Each can be restarted without the others and without stopping a site. The ports
are held by `vuuut-edge.socket`, so visitors wait a moment while the edge
restarts and are not turned away.

Every site is a service of its own too, `vuuut-site-<id>`, with a user of its
own (`vsite<port>`). It can see its own folder and the program it runs, and
nothing else of the platform: not `pro.json`, not the database, not another
site. How much memory and processor it may take is set per plan under
**Plans**. A site that goes over its memory is stopped, and starts again on its
next visit; the others do not notice. Your own sites have no limit.

The installer can be run again at any time, and over an installation with the
single `vuuut-pro` service: that one is stopped, and its data is used as it is.
Everything is away for the few seconds that takes. It needs systemd and cgroup
v2, which any current Ubuntu or Debian has.

```bash
journalctl -u vuuut-agent -u vuuut-panel -u vuuut-edge -f   # what they say
systemctl status 'vuuut-site-*'                             # the sites
```

---

## Certificates

Every address has a certificate of its own, ordered and renewed in the
background. **Domains → Certificates** in the owner dashboard lists them with
their expiry date and the reason when one could not be had.

- **Install SSL** appears wherever a certificate is missing or its renewal is
  failing, for the owner and for the customer on their own domain. A failed
  order is tried again by itself after 5 minutes, then more and more slowly.
- **Add your own certificate** takes a bought certificate, its chain and its
  key. It is used instead of the free one. Its owner is emailed three weeks
  before it expires, and a free one takes over if nothing is done.
- **Settings → SSL** connects the DNS host of your site addresses. All built-in
  addresses then share one wildcard certificate, so a new site has HTTPS at
  once and none of them count towards Let's Encrypt's weekly limit.

After updating from a version that used one shared certificate, that one goes
on being used until each address has its own.

## Your own sites and theme demos

**My sites** in the owner's dashboard installs Vuuut for your own use. There
is no customer, plan, trial or payment, and no billing check touches these
sites. Choose a theme from the library, its demo content, an empty site or a
copy of another of your sites. The themes come from `paths.themeSource`.

A **theme demo** is one of these with extra rules:

- Visitors open its admin with the email and password under
  **Settings → Theme demos**, which the sign-in page shows them. They can look
  at everything. The CMS refuses every change and every download, and the
  site's own forms take nothing in.
- It keeps a clean copy and goes back to it once a day, or when you press
  **Reset now**.
- It is hidden from search engines and sends no email.

**Themes** creates the demos of every theme at once and rebuilds those whose
theme has a newer version. To put them at `<theme>.demo.example.com`, set the
address under **Settings → Theme demos** and point the DNS record
`*.demo.example.com` at this server. Certificates are then installed one by
one, or once for all of them if a DNS provider is connected.

A site can be handed to a customer from its **Settings** tab, for payment or
free of charge, and taken back.

## What the server and the sites use

**Resources** in the owner's dashboard shows processor, memory, network and
disk over time, the busiest sites, what is on the disk, when it will be full
and how many more sites fit. Every site has the same under its **Resources**
tab, in both dashboards, and customers see all their sites under **Usage**.

Figures are kept per minute for two days, per hour for 90 days and per day for
two years, in the platform's own database. Counting never holds up a visitor:
it happens in memory and is written once a minute. Page views leave out the
admin and robots that say who they are.

**Alerts** are checked every five minutes: disk or memory nearly full, a site
that keeps stopping, unusual errors, a site using half the processor, two days
without a backup, HTTPS about to end. They are on the overview, and new ones
are emailed to the owners. The limits and addresses are under **Settings →
Alerts**. An install on `localhost` never sends any.

## Customers

**Customers** lists who pays, whose trial ends this week, who is late, who is
near a limit and who never finished. Any search can be saved for all staff or
downloaded for a spreadsheet. A customer's page has their sites, usage,
payments, every email they were sent, a history, and notes only staff see.

Payments and refunds are written down as the payment provider reports them,
so its webhook must be subscribed to the events listed under **Revenue → Payment messages**. Refunds
are made at the provider. A trial can be lengthened and a site made free of
charge under **Manage**, for a site nobody pays for through a provider.

Deleting an account closes its sites, deletes them after 30 days, and then
removes the person's name, address and notes. Payments stay, without a name.

## Updates

**Owner → Updates** keeps builds of Vuuut as versions, and a site runs one of
them. An update to another version goes in stages: your own sites, then a few
customers' (three, the smallest), and after a day everybody's. Both numbers are
under **Settings → Updates**. Each site is backed up, moved and looked at. If it
is not as well as before, it goes back to the version and content it had, the
update stops, and you get an email. **Everyone now** skips the waiting, for a
security fix. Customers can choose the hours for updates in their site's
settings.

A new build comes from one of these:

- **A build machine.** Press **Make a key**, then:

  ```bash
  PRO_URL=https://pro.example.com PRO_BUILD_KEY=vpb_… \
      deploy/send-build.sh cms ../vuuut/target/release/vuuut
  ```

  Both repositories have a GitHub workflow that builds and sends (`Send to Vuuut
  Pro` and `Build and send`), started by hand, with `PRO_URL` and
  `PRO_BUILD_KEY` as repository secrets. Build for the server's own system. The
  key lets its holder put programs on the server, so treat it like a password.
- **This server**, with **Build here**. It takes many minutes on a small one.
- **The build in `pro.json`**, with **Keep it as a version**.

With the three services the platform updates itself the same way: send a build
with `platform` in place of `cms`, and press **Switch to it**. If it does not
start, the version before it comes back by itself, database included.

## Sleeping sites

A site nobody visits is stopped after the time set in **Settings → General**.
Before that it is asked whether it is busy and when it next has work, such as a
scheduled post or a reminder, and it is started again a minute before. Every
site also runs at least once a day. This needs a Vuuut that answers
`/.vuuut/platform/status`; a site on an older version is simply not stopped.

### How many sites fit

Measured on 2026-12-26 with 300 copies of a magazine with 74 posts, 50 of them
visited all the time and 250 asleep. The machine was an Apple M3 laptop with
8 GB of memory that was also running other programs and the test itself, so a
server of its own should do better. It has not been measured on one yet.

| | |
|---|---|
| Memory of a site that is awake | about 50 MB |
| Memory of a site that is asleep | none |
| Memory of the platform itself | about 60 MB |
| 50 sites, 2,000 requests a second for 40 seconds | none failed; half in 0.9 ms, 95% in 5 ms, 99% in 25 ms |
| The home page of one site, kept in memory | 3,300 a second |
| The same page made anew each time | 70 a second |
| Waking a site, one at a time | 0.4 s, at most 0.7 s |
| Waking 5 at once | 0.8 s, at most 1.0 s |
| Waking 20 at once | 3 s, at most 5 s |

So memory decides, and it is the sites awake at the same time that count: about
15 for each GB that is left for them, however many are asleep. Processor time
is only short when many sites wake at once, or when pages cannot be kept in
memory. New sites keep their pages from the start. Sites from before
2026-12-26 do it once **Settings → Caching** is switched on in their admin.

## Backups

Every site is backed up to `data/backups`, once a day and the last five kept
unless its plan says otherwise.
Those are on the same disk as the sites, so also open **Backups** in the
owner dashboard and connect storage: each backup, and once a day the
platform's own database, settings and keys, is encrypted and copied to a
bucket at another company.

For Cloudflare R2 the screen lists the steps: create a private bucket, then an
API token with *Object Read & Write* on that bucket only, and enter the
account ID, the bucket and both keys. The storage is tried before anything is
saved. Leave the password empty and one is made for you. Then press
**Download** next to *Recovery sheet* and keep that file somewhere other than
this server: it has the password, and without it nobody can open the copies.

Sites kept on a MySQL server need `mysqldump` and `mysql` on this machine.

### After losing the server

On an empty server, with Vuuut and Vuuut Pro built, in an empty folder:

```bash
vuuut-pro restore-platform --endpoint https://<id>.r2.cloudflarestorage.com \
    --bucket <bucket> --access-key <id>     # asks for the secret and the password
vuuut-pro restore-sites                     # queues the newest copy of each site
vuuut-pro serve                             # restores them while it runs
```

Check `pro.json` in between: `publicAddresses` and the paths may differ on the
new server. Then point the DNS records at it.

---

### Restoring, staging and taking a site away

- **Restore** on a site's Backups tab puts everything, only the database or only
  the files back over the running site. A backup of how it is now is made
  first, so it can be undone for 7 days.
- How often sites are backed up, and how many are kept, is set per plan under
  **Plans**. Backups made before a restore, a staging push or an update are kept
  apart from those: the last three of each site.
- **Staging** copies a site to `<name>-staging.<your zone>`. The copy sends no
  email, takes no payments and asks for a password. It needs a CMS from the same
  day as this version.
- **Take this site with you** makes one file with the site and a `README.txt`
  that says how to run it on a server without this platform.
- Backups people upload to make a site from wait in `data/uploads` for at most
  three days, two for each account.

## Logs

`data/logs/<site>.log` is what the site writes. `data/logs/<site>.visits.log`
has one line per request, written by the edge: time, address, method, status,
milliseconds, path and browser. What follows the `?` is left out, and lines are
dropped after 30 days. Both are put away at 10 MB, and go when the site goes.

## Sites on MySQL

With `database.tenantUrl` every site has a database of its own on that server.
The CMS makes triggers, which MySQL refuses while its binary log is on, as it is
unless you turn it off. Allow it once, as an administrator:

    SET PERSIST log_bin_trust_function_creators = 1;

On MariaDB put `log_bin_trust_function_creators = 1` under `[mysqld]` and restart
it. `vuuut-pro db` tells you if this is missing. Backups and restores use the
`mysqldump` and `mysql` programs, so both have to be on the server.

## Troubleshooting

| Symptom | Cause | Fix |
|---|---|---|
| `no deployment directory at .../run` | An older `run.sh` that would not bootstrap | `git pull`, then `./run.sh start` |
| `paths.vuuutBinary points at … which does not exist` | Vuuut not built, or wrong path | `cargo build --release` in Vuuut; check `paths.vuuutBinary` |
| `could not find the "vuuut" binary on PATH` | No checkout was found at setup, so the config has a bare name | Set `paths.vuuutBinary` to your `target/release/vuuut` |
| `paths.themeSource … does not exist; skipping` | Wrong path; sites are created with no theme | Point it at `vuuut/content/themes`, then recreate the site |
| `port 8080 is held by something that is not this platform` | Another process, often a second deployment | `PRO_SERVER__PORT=8099 ./run.sh start` |
| Started, but nothing on the port | Startup failed after the fork | `./run.sh log` — a bad config or a failed migration says so there |
| A site 502s or hangs on first load | The site's process is starting, or failed to | `./run.sh tenants`, then `./run.sh log` |
| Sites still running after the platform stopped | Forced stop or a crash; they hold their databases open | `./run.sh reap` |

`./run.sh` with no arguments lists every command.


## Managed email with Amazon SES or Mailgun

Open **Console → Settings → Email → Amazon SES**, then enter the AWS region and SES
SMTP username/password, and save. For credentials downloaded through Mail Manager,
also paste the CSV's **SMTP Endpoint** into **SES SMTP endpoint**. Use the plain
**Username** and **Password** columns; SMTP handles Base64 encoding itself.
The endpoint is optional for standard regional SES credentials. In **Settings → Email**, set **From address** to an identity verified in
that region. Choose **Amazon SES (SMTP)** as the platform transport to use SES
for account verification, password resets, and other platform messages.

For tenant newsletters, choose **Platform Amazon SES** or **Platform Mailgun**
under **Settings → Email → Tenant email provider**. Mailgun requires a sending API key,
sending domain, region, and a verified From address. Its webhook signing key is
optional for sending and required for authenticated Mailgun event ingestion.
The platform's transactional transport remains separately selectable when
Mailgun handles newsletters.

Save the provider credentials first, then select tenant delivery on the Email
page. An incomplete managed provider is rejected before settings are saved. A durable job applies the latest configuration to every
existing site and restarts running tenant processes; sleeping sites read it on
their next start. New sites inherit the same policy. Individual site failures
retry independently through the jobs queue. Saving **Tenant configures their
own** removes the policy and restores each site's previous mail settings.

When managed delivery is active, both SES and Mailgun configuration are locked
in tenant screens and through the tenant Admin API. Platform credentials stay
out of the tenant settings database and downloadable backups. Backups retain
plan settings, and restoring a backup applies the current platform credentials.
Plan changes and suspensions preserve the managed email policy.

The same settings can be seeded in `pro.json` (console settings take priority):

```json
{
  "mail": {
    "transport": "ses",
    "tenantProvider": "ses",
    "fromAddress": "news@example.com",
    "fromName": "Your publication",
    "ses": {
      "region": "us-east-1",
      "maxSendRate": 1,
      "user": "SES_SMTP_USERNAME",
      "pass": "SES_SMTP_PASSWORD"
    }
  }
}
```

To use managed Mailgun instead, set `mail.tenantProvider` to `mailgun` and fill
`mail.mailgun.apiKey`, `mail.mailgun.domain`, and `mail.mailgun.baseUrl`
(`https://api.mailgun.net/v3` for US or `https://api.eu.mailgun.net/v3` for EU).
Set `mail.mailgun.webhookSigningKey` for Mailgun event verification. Configure
`mail.transport` and its credentials separately for transactional messages.

SES uses mandatory STARTTLS on port 587. Generate **regional SMTP credentials**
in SES; the password differs from an AWS API secret access key. Verify the
sender in the same region and request production access if needed. See
[Amazon's SMTP setup guide](https://docs.aws.amazon.com/ses/latest/dg/send-email-smtp.html).
This integration sends through SMTP; SES delivery, bounce and complaint events
are not ingested through SNS. Mailgun's existing event handling remains available.


SES newsletters reuse connections across batches and send one personalized message
per subscriber, with a `List-Unsubscribe` header. Explicit temporary SMTP refusals
are retried with backoff; permanent refusals are recorded as failed recipients.
Use **Email → Amazon SES → Newsletter messages per second** (`mail.ses.maxSendRate`) to
set the per-newsletter rate (default 1). Allocate your SES account rate across
concurrent tenant sends and reserve capacity for transactional email; this setting
is not a shared account-wide quota coordinator. AWS enforces account quotas.


## Console settings pages

`/owner/settings` is a searchable directory, matching the CMS settings layout.
Open General settings, Signup & security, Billing, or Email. Billing contains
payment processor credentials, and Email contains the Amazon SES and Mailgun
settings. Each page has a Save button and a back link. Provider credentials
remain write-only and role restrictions apply. Search links to individual
fields. The directory also links to Staff, Plans, and History.


## Plans, extras, coupons and revenue

Everything about money is under **Revenue** in the owner dashboard.

- **Plans.** `pro.json` only says what to start with. The first change on the
  Plans screen moves the plans into the database, and from then on they are
  edited there. A change is for new customers; whoever bought the plan keeps
  the version they bought, unless you choose “Everybody on this plan” or move
  them from the plan's page. What somebody pays never changes from here: that
  is the price at the payment provider. When you change a price, make a new
  price or product there and enter its ID. The earlier one is still recognised.
- **Limits.** Storage, traffic, emails, staff, domains, members, memory,
  processor, backups, a staging copy, paid themes, and which apps are included.
  No plan has a traffic limit until you set one. An app that is not included
  cannot be opened in the site's admin (this needs the CMS of 2026-12-26 or
  later); what the site already published with it stays online.
- **Extras.** More storage, traffic, emails or domains for one site, or one more
  site at a lower price. Each is a recurring product of its own at the provider.
  Staff can give extras free of charge in a site's settings.
- **Coupons.** Made here and at the provider at once, checked here. Gumroad has
  no way to make them from outside: create the same code on the product there.
- **Too much use.** The customer is told at 80% and again at 100%, with what the
  next plan has. Emails stop until the next billing month, uploads wait for
  room, and a site over its traffic is slowed down after the days set in
  **Settings → Limits**. No site is closed for it.
- **Paid themes.** Starter has none, Creator one per site, Business all. What
  somebody bought in the theme shop is found by their confirmed email address:
  at once through the webhook when the shop is the same Polar organization, or
  when they press **Look for my themes**. A shop in another organization needs
  its token in **Settings → Theme shop**. Products are matched by the theme's
  name.
- **Receipts and invoices.** Every payment has a PDF. Polar, Paddle and Gumroad
  sell to the customer themselves, so theirs is the invoice for the tax office
  and ours is a receipt; with Stripe ours is the invoice. Enter your name,
  address and tax number in **Settings → Invoices**.

Paddle has no payment page of its own: it opens over `/checkout/paddle`, which
needs the **Client-side token** in Settings, and this platform's domain approved
in Paddle.

To try payments without a provider, on a platform at a local address only, set
`billing.testApi` in `pro.json` to the address of a stand-in for their APIs.

## Signing in, teams and staff

**Two steps.** Customers and staff can add an authenticator app and passkeys
under Account. On a public address everybody on the staff has to: whoever has
neither is asked to set up an app after the password, the next time they sign
in. Settings → Signup & security switches that off. An install on your own
computer never asks.

Passkeys belong to the address they were made on. When the panel moves to
another address, they have to be made again; the authenticator app keeps
working. So sign in with the app first after a move.

Somebody who lost the phone and the recovery codes is let back in by another
owner (Staff → Reset two steps), a customer by an administrator (Customers →
Manage). When no other owner is left:

```sh
vuuut-pro reset-two-step --email you@example.com
```

**Teams.** A customer invites others under Team, to the whole account or to one
site, as owner, billing, developer or viewer. Each has an account of their own
and changes between accounts in the menu. A site can also be given to somebody
else for good, under Settings on its page. What the first owner paid through a
payment provider has to be cancelled first; the days that are left go along.

**Staff.** On top of the three roles, an owner closes parts of the console for
somebody or lets them only look: Staff → What they see. Whoever opens a
customer's site says why, and the customer reads it on the site's Settings tab.

## Support, notices and the status page

- **Support** has the requests of customers. Before they write, the dashboard
  looks for an answer in the help centers named in Settings → Support, which
  are vuuut.com's unless you change them. The words the customer typed are sent
  there, and nothing about who they are. New requests are emailed to the address
  set there, or to where alerts go.
- **Notices** are shown at the top of the dashboard of all customers or of one
  list from the Customers screen, and can go out by email as well.
- **The status page** is at `/status`, with the same as JSON at `/status.json`.
  It says what you write under Notices → Status page. It runs on this server, so
  it cannot tell anybody that the whole server is down.
- **Automatic emails** are listed, shown and switched off under Notices →
  Automatic emails. None leave an install on your own computer.

## The API, webhooks and the terminal

Customers make keys under Account → API, owners under API in the console. A key
of the console reaches every site. The page lists every address and right.
Keys are shown once and kept as a hash.

```sh
curl https://pro.example.com/api/v1/sites -H "Authorization: Bearer vp_…"

export VUUUT_PRO_URL=https://pro.example.com VUUUT_PRO_KEY=vp_…
vuuut-pro sites
vuuut-pro site backup my-site
vuuut-pro help
```

Webhooks send a signed POST when something happens to a site. A message that
does not arrive is tried again five times over about eleven hours, and an
address that misses twenty in a row is switched off. Only addresses on the
internet are called: one that leads into the server's own network is refused.

## Monthly email allowances and usage

Every monthly and yearly plan includes custom integrations and API access,
social web and custom fields, paid memberships via Stripe, and analytics.

Every public plan includes a monthly allowance: Starter **5,000**, Creator
**25,000**, and Business **100,000** emails. The same monthly volumes apply to
yearly subscriptions. Edit individual plan volumes at **Revenue → Plans**.
A change is for new customers, or for everybody on the plan when you say so.
Old catalogues without an email ceiling adopt the tier defaults.

One newsletter recipient or one transactional message counts as one email.
The allowance counts provider-accepted submissions; inbox delivery is a separate
provider event. Failed and blocked attempts do not consume volume. Sends reserve
capacity atomically before contacting SES, Mailgun, SMTP, or direct delivery,
so concurrent newsletters and regular mail share one budget. Pending or
interrupted reservations retain capacity conservatively. The volume renews on
the subscription's monthly anniversary, even if its invoice is annual.

**Settings → Email → Stop sending at the email allowance** defaults to on.
A site's console detail page can inherit that default, stop at its allowance,
or continue counting and sending beyond the allowance. Changing this policy
queues a tenant configuration update. Suspending a site retains its suspended
plan restrictions; no site is restored or reopened by usage reporting.

The site's **Email sending** section shows sent, remaining and pending volume,
newsletter and transactional totals, failed/blocked attempts, daily activity,
and sending providers. A running site is queried on page load. Sleeping sites
show a dated cached report; **Refresh usage** wakes the site to collect a new
report. The platform uses its existing Admin API integration key and keeps
report data private. Update both binaries for reporting and enforcement.

Known historical newsletter submissions are imported into the usage ledger.
Transactional mail sent before this feature was installed has no historic
ledger and cannot be reconstructed; its usage is tracked from installation.

For optional native analytics provisioning, staff access and CMS reports, see
[NATIVE_CLICK.md](NATIVE_CLICK.md). Enable it only after registering this
platform at the independent Click service and deploying the matching CMS build.

## Vuuut Explore

[Vuuut Explore](https://explore.vuuut.com) is the public directory of sites
made with Vuuut, a program of its own (`vuuut-explore`). It lists every site
that is up here: customers' sites, your own and the theme demos. Give it a
key, made with `openssl rand -hex 32`, in `pro.json`:

```json
"explore": { "key": "…" }
```

and the same key to Explore as `EXPLORE_PRO_KEY`. It then reads
`GET /api/platform/explore` every ten minutes, which tells the address, name,
theme and kind of each site and nothing about its owner. Staging copies,
suspended sites and sites waiting for their first payment are left out. A
site with a password before it is not shown, and an owner can take a site off
in its admin, under Settings, Vuuut Explore. Without a key the address does
not exist.
