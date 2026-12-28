# Vuuut Pro: the hosting panel plan

Written 2026-12-25 after reading the vuuut-pro code, the local platform
database and the parts of the CMS it depends on. Phase 0 was built the same day, except for the live update (0.10).
Tick tasks as they ship, and add a line to the log at the end.

## The goal

Vuuut Pro becomes a real hosting panel, made only for Vuuut. Today it is a
sign-up form that starts sites, with a few buttons around it.

Three rules decide what goes in:

1. **Everything about a site can be done from the panel.** Nobody needs SSH
   to find a log, restore a backup, open the database or see why a site is
   slow.
2. **It knows Vuuut.** A general panel sees a process and a folder. This one
   also knows the theme, the apps in use, the scheduled posts, the newsletter
   being sent and the demo content.
3. **The owner is not a customer.** Demo sites and your own websites run on
   the same platform with no account, plan, payment or trial.

## What is there now

Keep these; they work and are well tested:

- One process, database and folder per site, and an edge that routes by
  hostname.
- Sleeping sites that start again on the next visit.
- Four payment providers with signed webhooks, late-payment handling and a
  grace period.
- Custom domains with DNS checks and automatic records at Cloudflare and
  Hostinger.
- Staff roles, an audit log, a job queue and nightly backups.
- Updates started from the console.
- Monthly email allowances, counted by the CMS.

What is missing compared with a hosting panel:

| Area | Today |
|---|---|
| Own sites | Not possible. Only a customer can create a site, and every site needs a customer account. |
| Server details | None. No CPU, memory, disk or traffic, for the server or a site. |
| Site details | Members, posts, total storage and emails, measured once a day. |
| Subscriber details | A name, a list of sites and a list of subscriptions. No payments, usage or activity. |
| Logs | One file per site on the server. Not shown anywhere, never trimmed. |
| Database | Not reachable, not even for the owner. |
| Backups | Kept on the same disk as the sites. Restore works only when the site has no files. |
| Staging | None. |
| Plans | Prices, limits and names are edited in `pro.json` on the server. |
| Sign-in | No limit on password attempts and no two-step sign-in, for customers or staff. |

## Faults found while reading

These come before any new feature. Each was found in the code; the first was
also confirmed in the local database.

1. **Every expired trial adds a new subscription each hour and emails the
   customer each hour, forever.** `housekeeping_pass` calls `upsert` without
   a provider id, which always inserts. The original row stays `trialing`, so
   it is found again on the next pass. The local database has 587 such rows
   from 3 trials. (`pro-web/src/worker.rs`, `pro-db/src/subscriptions.rs`)
2. **Sleeping sites miss their schedule.** The CMS publishes scheduled posts,
   sends booking reminders, runs automations and takes its own backups from
   timers inside the process. A site is stopped after 15 minutes without a
   visit, so a post set for 9:00 waits for the first visitor after 9:00. A
   newsletter still being sent when the 15 minutes run out is also cut off.
3. **All hostnames share one certificate.** `rustls-acme` orders a single
   certificate for the whole list:
   - Let's Encrypt allows 100 names per certificate, so about 100 addresses
     is the limit for the platform.
   - One domain with broken DNS can block renewal for everyone.
   - Each new site changes the list, so the cached certificate no longer
     matches, and HTTPS fails for every site until a new one is issued.
   - Every customer's domain is visible in every other customer's
     certificate.
4. **A crashed site gives errors for up to a minute.** The edge asks
   `is_running`, which reads a saved flag, so it keeps sending visitors to a
   process that has gone until the next sweep.
5. **Storage limits are shown but not enforced.** `max_storage_bytes` is only
   used to draw a meter. A 5 GB plan can fill the disk.
6. **Monthly revenue is overstated.** The figure counts trials, late payers
   and sites created by hand as paying.
7. **The home page promises two things that are not true:** backups "kept
   off-box" and "zero-downtime upgrades".
8. **Payment keys and site keys are stored as plain text** in the platform
   database. The encryption written for DNS tokens (`secret_box`) is not used
   for them.
9. **Domain checks never give up.** The limit of 48 attempts restarts every
   hour. One local domain has 331 finished and 52 failed checks.
10. **Restoring a site uses the plan from `pro.json`,** not the plan as edited
    in the console, so an edited email allowance is lost.

The live server also runs a CMS from 12 December, without the later security
fixes (as noted on 23 December; not checked again today).

---

## Two separate dashboards

Vuuut Pro has two dashboards, and they stay separate:

| | Owner dashboard | Subscriber dashboard |
|---|---|---|
| Address | `/owner` | `/dashboard` |
| Who | You and your staff | People who pay for hosting |
| Sign-in | Staff accounts, two-step sign-in required | Their own account, separate table and cookie |
| Sees | Every site, every subscriber, the server, the money | Only their own sites, usage and invoices |
| Menu | The sections below | A short one: Sites, Domains, Usage, Billing, Team, Support, Account |

A subscriber can never reach an owner page, and a staff sign-in is not a
subscriber account. They share one visual design: the CMS admin's own look
(liquid glass over Material 3), so moving from either dashboard into a site's
admin feels like one product. Plain wording and no decorative status badges.

### Subscriber dashboard

| Section | What it holds |
|---|---|
| **Sites** | Their sites with status, usage and a button to open the admin; new site |
| **Domains** | Their domains, DNS steps and connected DNS providers |
| **Usage** | Storage, visits, members and emails for all their sites |
| **Billing** | Plan, next payment, invoices, payment method, cancel |
| **Team** | People they invited, per account or per site |
| **Support** | Help articles and their requests |
| **Account** | Profile, password, two-step sign-in, devices, export, delete |

### Owner dashboard

| Section | What it holds |
|---|---|
| **Overview** | What needs attention first, then server health, sites, revenue and sign-ups this month |
| **My sites** | Own websites, theme demos and test sites. No billing anywhere. |
| **Customer sites** | Every subscriber's site, with filters by plan, usage, version and health |
| **Subscribers** | People, what they pay, what they use, what happened |
| **Resources** | Server, busiest sites, disk, bandwidth, trends |
| **Domains & certificates** | Every hostname, its DNS and its certificate with expiry date |
| **Backups** | Every site's last good backup, storage used, failures |
| **Billing** | Revenue, invoices, failed payments, plans, coupons |
| **Themes** | The theme library and who may use what |
| **Updates** | Versions, staged rollouts, roll back |
| **Activity** | Jobs, webhooks, audit log, emails sent |
| **Settings** | Platform, staff, mail, payment providers, security |

### One site

Each dashboard has its own page for a site, at its own address and with its
own permissions. They have the same tabs in the same order, so a subscriber
and the owner helping them are looking at the same thing. The owner's page
adds the Database tab, billing actions and the server's own figures.

| Tab | What it does |
|---|---|
| **Overview** | Address, status, version, plan, theme, screenshot, usage against limits, recent events; open the admin in one click |
| **Resources** | CPU, memory, requests, bandwidth, response time, errors, cold starts, over 24 hours, 7, 30 or 90 days |
| **Domains** | Addresses, DNS records to copy, certificate state, redirects |
| **Backups** | Take, download, restore in place, restore to a new site, schedule |
| **Staging** | Copy the site, change it, push it live |
| **Database** | Owner only: look at tables for support, using `vuuut-db` |
| **Logs** | Site log and visitor log, live, searchable, downloadable |
| **Themes** | Install, switch and update themes, or upload a zip |
| **Schedule** | What the site will do next: posts, newsletters, reminders, feeds |
| **Email** | Allowance, sends per day, failures, SPF/DKIM check |
| **Security** | Password wall, blocked addresses, admin access by address |
| **People** | Who can manage this site in the panel |
| **Settings** | Name, address, always on, maintenance mode, transfer, delete |

## What each person needs

The full list, so nothing is forgotten. The number is where it is built.

### The owner

| Need | Phase |
|---|---|
| Install Vuuut for my own websites and theme demos, without a subscription | 1.3 |
| Create, reset and refresh all theme demos together | 1.5 |
| Give a customer a free site, or hand over one of mine | 1.2, 1.6 |
| See the server: CPU, memory, disk, traffic, room left | 2.2 |
| See which sites use the most, and set limits | 2.2, 4.3 |
| Know everything about a subscriber: plan, payments, usage, sites, history | 2.4 |
| Find subscribers by trial, late payment, usage or inactivity | 2.5 |
| Change a plan, extend a trial, credit, refund, suspend | 2.4 |
| Create a subscriber and their site by hand | 1.6, 2.4 |
| Edit plans, prices and limits in the panel | 5.1 |
| Coupons and extras | 5.5 |
| Invoices, revenue, failed payments | 5.3, 5.4 |
| Decide which themes and apps each plan includes | 5.2, 5.6 |
| Update all sites safely, and go back if it fails | 4.5 |
| Backups of every site, off the server, that can be restored | 0.6, 3.2 |
| Sign in to a site's admin in one click to help | 1.7 |
| Logs, health and warnings before a customer notices | 2.7, 3.1, 3.8 |
| Send a notice to customers; answer help requests | 6.4, 6.5 |
| Staff with limited rights, two-step sign-in, a record of who did what | 6.1, 6.3 |

### The subscriber

| Need | Phase |
|---|---|
| Go from sign-up to a finished site: purpose, theme, sample content, address | 7.2 |
| Open the site's admin in one click | 1.7 |
| Connect a domain with clear steps, automatic DNS and HTTPS | exists, 0.2 |
| Put a site in folders of a website elsewhere (`/blog`, `/store`), with a Cloudflare Worker set up from a token, or code for nginx, Apache and Caddy | done 2026-12-28: `fronts.rs`, `passing_on.rs`; needs a site version with `/.vuuut/platform/folders` |
| Install SSL when it is missing, or use a premium certificate | 0.2 |
| Install, switch and update themes | 3.6 |
| Bring a site in from Ghost, WordPress, Substack or a backup | 3.10 |
| See storage, visits, members and emails against the plan's limits | 2.6 |
| A warning before a limit is reached, and an easy upgrade | 0.5, 5.7 |
| Automatic backups, and restore by themselves | 0.6, 3.2 |
| A staging copy to try changes | 3.4 |
| Maintenance mode and a password wall | 3.9 |
| See that the site is healthy, and why if not | 3.8 |
| Email that arrives: SPF and DKIM checked for them | 3.8 |
| Upgrade, downgrade, cancel, change card, download invoices | exists in part, 5.3 |
| Several sites in one account; more staff on a site | exists, 6.2 |
| Invite a colleague or developer; transfer a site | 6.2 |
| Two-step sign-in, devices and sign-out everywhere | 6.1 |
| Help from inside the panel | 6.4 |
| Take the site away, delete the account, export the data | 3.11, 6.8 |

**Not included, by decision (2026-12-25):** a file manager, FTP and SFTP.
Media is managed in the site's own admin, themes in the Themes tab, and a full
copy comes from Backups. Subscribers do not get raw database access either.

---

## Phase 0: Safe to run

Nothing new to see, but every later phase stands on it.

- [x] 0.1 The ten faults above. The four that needed more than a fix are
  0.2 to 0.6. Also found and fixed on the way:
  - A site that cannot start is reported at once, not after 30 seconds.
  - Sites left running by a platform that was killed are stopped and started
    again properly, instead of answering unsupervised on an old version.
  - Domain checks no longer fail on machines with an IPv6 nameserver line that
    the DNS library refuses.
  - One slow domain check no longer holds up every backup and restore: domain
    checks have a queue of their own, and two other jobs run side by side.
  - Emails the platform sends by itself (trial ended, site hidden, storage
    full, certificate expiring) go out only from a public address, never from
    a local install.
- [x] 0.2 **One certificate per hostname,** with a wildcard for built-in
  addresses (Settings → SSL), **Install SSL** where one is missing or failing,
  and **Add your own certificate** for owner and subscriber. The shared
  certificate of earlier versions fills in until each address has its own.
  New crate `pro-certs`; migration 0009.
- [x] 0.3 **A contract between the panel and the CMS** at `/.vuuut/platform/`:
  `status`, `schedule` and `login`. The secret is worked out per site and
  given when it starts, so it is in no database and no backup. The old
  integration keys are gone from the platform; integrations called “Vuuut
  platform” in existing sites do nothing any more and can be deleted.
  Applying limits without a restart was left out: a restart usually takes under
  a second, and 4.6 removes even that.
- [x] 0.4 **Wake on time.** Tried for real: a site went to sleep, was started
  a minute before its scheduled post, and published it.
- [x] 0.5 **Storage limits** on uploads, themes and backups, with emails at 80%
  and 100%.
- [x] 0.6 **Backups off the server,** encrypted with the owner's password, to
  Cloudflare R2 or any S3 storage, with the platform's own database, settings
  and keys. Every archive is read back after it is made. MySQL databases are
  included. `restore-platform` and `restore-sites` rebuild everything on an
  empty server; tried for real from the copies alone, against a local
  stand-in for the storage. **Still to do with a real R2 bucket.**
- [x] 0.7 Payment keys, mail passwords, tokens and certificate keys are
  encrypted in the database; ones already stored are encrypted at the next
  start. A site's own config file still holds the mail password it needs,
  readable only by the platform's account.
- [x] 0.8 Limits on sign-in, sign-up and password reset attempts. A stranger
  guessing at an address does not lock its owner out.
- [x] 0.9 Site logs are put away at 10 MB, and three old ones are kept.
- [x] 0.10 Rehearse the update on copies of the live sites, then update the
  live CMS and panel together. Done on
  2026-12-27 as a fresh installation instead; see the log.

**Done when:** a sleeping site publishes a scheduled post on time, adding a
domain leaves other sites' HTTPS untouched, and a site can be rebuilt from the
off-server backup alone.

## Phase 1: Own sites, demos and the new shell

The part asked for most directly: install Vuuut for own use, no subscription.

### How it works

A site gets a **billing mode**:

| Mode | Who | Billing |
|---|---|---|
| `internal` | You | None. No customer, subscription, trial or suspension. |
| `complimentary` | A customer given a free site | None until an optional end date |
| `subscription` | Everyone else | As today |

Internal sites belong to one hidden house account that nobody can sign in to,
so the rest of the code keeps its rule that a site has an owner. They use a
built-in plan with no limits, which is never sold or listed. One function,
`is_billed(site)`, is asked by every billing sweep, webhook, payment screen
and revenue figure, so no path can suspend your own site.

- [x] 1.1 New shell and navigation for both sides, and the one-site screen
  with its tabs. Existing pages move into it.
- [x] 1.2 Migration: `billing_mode`, `purpose` (website, demo, staging, test),
  `complimentary_until`, `always_on`, `noindex`, labels, and the house
  account.
- [x] 1.3 **New site for own use** (owner and administrators):
  1. Purpose and name
  2. Address: a platform address or your own domain
  3. Theme, picked from the library with screenshots
  4. Content: empty, the theme's demo, sample content for chosen apps, or a
     copy of an existing site
  5. Admin sign-in: a person on staff, or a generated password
  6. Options: always on, hidden from search engines, password wall, limits
- [x] 1.4 Progress shown step by step while the site is built, as a job, with
  a retry that continues where it stopped.
- [x] 1.5 **Theme demos as a group:**
  - Create demos for all themes at once, at `<theme>.demo.vuuut.com`
  - A saved clean copy per demo and a reset every night, or by button
  - Refresh one or all when a theme is updated
  - A thin bar on the demo with the theme name, the price and a link to buy
  - Demo admin access with a username and password shown to visitors,
    strictly read-only: the CMS refuses every create, edit and delete on the
    server, whatever the screen offers
  - Links written back to the theme's page on vuuut.com
- [x] 1.6 Hand a site over: internal to a customer (with a plan and a start
  date), and back. Create a customer and their site by hand.
- [x] 1.7 One-click sign-in to any site's admin, recorded in the audit log.
  For a customer's site, only when the customer has allowed support access.
- [x] 1.8 Bulk actions on a list of sites: restart, back up, update, reset,
  label, delete.

**What changed while building it:**

- A site's address is given at creation and a domain of your own is added
  afterwards, on its Domains tab, as for a customer.
- The password wall (1.3) waits for 3.9, which builds it for subscribers too.
- vuuut.com is not written to (1.5). The Themes page has a list of demo
  addresses to copy instead.
- The public side of a demo takes nothing in either, apart from a cart: what
  a visitor wrote would be on show in an admin that is open to everybody, and
  a sign-up form that sends email could be used to bother strangers.
- "Update" is not among the bulk actions (1.8): every site runs the same
  Vuuut, updated for all of them on the Updates page.
- A demo that is handed over leaves the demo address, its public account is
  switched off, and search engines may list it.

**Done when:** you can go from the panel to a running demo of any theme
without a customer account, and billing sweeps, webhooks and revenue ignore
it, proved by tests.

## Phase 2: Resources and subscriber details

### Collecting

| Source | What it gives |
|---|---|
| The edge, which sees every request | Requests, bandwidth in and out, response codes, response time, cold starts |
| The operating system | CPU, memory, open files and restarts per site; load, memory, disk and network for the server |
| The site's `status` | Members, posts, orders, emails, database size, storage per folder |

The edge counts in memory and writes once a minute, so a visit never waits
for a database write. Readings are kept per minute for 48 hours, per hour for
90 days and per day for 2 years.

- [x] 2.1 Collection, the `site_metrics`, `server_metrics` and `site_storage`
  tables, and the clean-up of old readings.
- [x] 2.2 **Resources screen:** CPU, memory, disk and network over time;
  running and sleeping sites; the busiest sites by each measure; disk split
  into sites, backups, logs, builds and free; days until the disk is full at
  the current rate; room for how many more sites.
- [x] 2.3 **Resources tab per site,** with storage split into images, media,
  files, themes, database and backups, and the largest files.
- [x] 2.4 **Subscriber screen:**
  - *Profile:* contact details, verified email, sign-ins, devices, team
  - *Money:* plan, price paid, next renewal, trial end, total paid, every
    invoice and refund, failed payments, discount
  - *Usage:* each site against each limit, over time, and what they are close
    to reaching
  - *Sites:* theme, apps in use, version, last visit, last backup, health
  - *History:* one timeline of sign-ups, payments, plan changes, emails sent
    to them, support messages and staff actions
  - *Notes and labels* for staff
  - *Actions:* change plan, extend trial, give a free period, credit, refund,
    suspend, export their data, delete the account
- [x] 2.5 Subscriber list with filters that answer real questions: trials
  ending this week, late payments, over 80% of a limit, no visit in 30 days,
  highest usage, never finished setting up. Saved filters and CSV export.
- [x] 2.6 **Usage for the customer too:** the same charts for their own sites.
- [x] 2.7 Alerts by email and in the panel: disk nearly full, memory nearly
  full, a site that keeps crashing, a failed backup, a certificate near its
  end, errors above normal, a site using far more than its plan expects.

**What changed while building it:**

- There is no job that turns minutes into hours: each minute is added to its
  minute, hour and day at once (`pro_db::metrics`).
- Payments and refunds (part of 5.3) are recorded here already, because a
  subscriber's page needs them. PDFs and tax details stay in 5.3.
- Refunds and credits for somebody who pays through a provider are made at the
  provider, with a link from each payment. Buttons for them here belong with
  5.8, where every provider is tried in its test mode.
- Extending a trial or giving free time works for sites that no provider
  charges for.
- "Using far more than its plan expects" (2.7) means half of the server's
  processor over an hour, until plans have limits for it (4.3, 5.2).
- "Apps in use" comes from the CMS, so sites report it once they run the CMS
  of the same day.
- The panels run no script, so what a chart shows on hover is in the page
  already and the stylesheet reveals it (`pro_web::charts`).
- Found on the way: a refund from Gumroad was taken for the sale arriving
  twice and dropped; Stripe moved the subscription's place on an invoice in
  2025, and both places are read now.

**Done when:** you can say, from the panel alone, which site used the most of
the server yesterday, what a given subscriber has paid, and when the disk will
fill.

## Phase 3: The site toolbox

- [x] 3.1 **Logs:** the site log and a visitor log from the edge, live, with
  search, level filter and download.
- [x] 3.2 **Restore in place,** with a safety backup taken first so it can be
  undone. Restore everything, only the database or only the files. Restore
  into a new site.
- [x] 3.3 Backup schedule and retention per plan; always kept before an
  update, a restore or a staging push.
- [x] 3.4 **Staging:** copy a site to a private address with email sending and
  payments switched off, then push back files, theme, or everything. Warn
  when the live site has new members or orders since the copy.
- [x] 3.5 **Database, for the owner only:** `vuuut-db` built in, read-only,
  opened with a short-lived pass for that one site instead of a password.
  Opening a customer's database is written to the audit log.
- [x] 3.6 **Themes tab:** install, switch and update themes from the library,
  or upload a theme zip.
- [x] 3.7 **Schedule tab** from the CMS contract.
- [x] 3.8 Health checks per site: home page answers, certificate valid, DNS
  right, mail records right, broken theme, slow pages. Uptime history.
- [x] 3.9 Maintenance mode, password wall, blocked addresses and redirects at
  the edge, working even while the site is stopped.
- [x] 3.10 **Bring a site in:** from Ghost, WordPress, Substack or a feed (the
  CMS importer already does this), from a Vuuut backup, or from another Vuuut
  host. Offered in the new-site steps, not hidden in the admin.
- [x] 3.11 Take a site out: a full archive that runs on a self-hosted Vuuut,
  with the exact commands.

**What changed while building it:**

- One set of handlers serves both dashboards. The address says which one it is
  (`pro_web::here`), and a subscriber's request goes through the same check of
  who owns the site as everywhere else.
- A staging copy is a site with `staging_of` set. It is in no list, is not
  billed, has no page of its own (its site's Staging tab is the page), and asks
  visitors for a password. The CMS itself refuses to send email, take payments,
  call webhooks or post to social media while it is one.
- Restores and staging pushes are one job (`put_back`). It makes a safety
  backup, swaps the files, starts the site and swaps back if it does not come
  up. Undo is a restore of the safety backup. Three safety backups are kept
  apart from the scheduled ones.
- The database page is written for the panel instead of building `vuuut-db` in:
  that tool can write and has a box for SQL, and this one must not. Passwords,
  keys and tokens are masked. It is for the owner role only.
- Redirects, blocked addresses, the maintenance page and the password are held
  in memory at the edge (`pro_web::rules`) and answered before the site is
  started. Payment messages get past a closed door.
- The visitor log keeps paths without what follows the `?`, for 30 days.
- A new site can start with a theme and its demo, a site from Ghost, WordPress,
  Substack or a feed, an uploaded Vuuut backup, or a copy. Those are built in
  steps with a progress page; an empty site is still made at once.
- An update now makes a backup of each site before restarting it, and leaves a
  site alone when that backup fails.
- Found on the way, all on MySQL: with its default settings a server refuses
  the CMS's triggers, so no site could be made (`vuuut-pro doctor` and
  `vuuut-pro db` now say what to run); current versions of `mysqldump` failed
  for want of a right; and a dump could not be loaded again at all, because of
  one trigger's semicolon and the name of the user who made it. Dumps are put
  right when they are made and again when they are loaded.
- Also found: red text buttons could not be read in dark mode, and the owner's
  copy of a site was given the theme that was selected in the form.

**Done when:** a subscriber can change a theme on a copy, put it live, undo it,
and see in the log who visited meanwhile, without asking anybody.

## Phase 4: Isolation and updates

- [x] 4.1 **Split into three programs:** the edge (public ports), the panel
  (screens and billing) and an agent (starts sites, reads usage, makes
  backups). Restarting the panel then no longer stops every site. The agent
  speaks over a local socket now, and over the network when a second server
  is added.
- [x] 4.2 **A system user, memory cap, CPU share and process limit per site,**
  using systemd. Today all sites run as one user, so a flaw in one could read
  another's files. The current method stays for local development on a Mac.
- [x] 4.3 Limits per plan for memory and CPU, shown in Resources.
- [x] 4.4 **Versions as a library:** each build kept with its commit and
  notes. A site records which version it runs.
- [x] 4.5 **Staged updates:** own sites first, then a few customers, then
  everyone, stopping by itself when a site fails its health check. A backup
  before each, and the old version restored with it if the update fails.
  Customers can choose a time for updates.
- [x] 4.6 Handover without a gap: start the new process beside the old one and
  switch when it answers. Needs care with SQLite, where only one process
  should write; if it cannot be made safe, hold requests for the second or
  two it takes instead of showing an error.
- [x] 4.7 Build away from the server (CI or a build machine) and send the
  finished program. A build on the 2-core server takes about 20 minutes and
  competes with the sites.
- [x] 4.8 The panel updates itself the same way.

**What changed while building it:**

- The three programs are one binary with three roles (`vuuut-pro edge`, `panel`,
  `agent`), and `serve` is still all of it in one, for a Mac. A screen that needs
  a file or a process touched asks through `pro_web::agent::Ask`: in one program
  that is a function call, in three it goes over the agent's socket.
- All jobs, backups and builds are the agent's. The edge and the panel hear of
  changes through the `signals` table, which they look at once a second; that
  would work for a second server as well.
- A site is a systemd service, so it goes on when any of the three restarts, and
  the agent takes it over again. Inside, it sees an empty data folder with only
  its own folder in it.
- Handover (4.6) is by holding requests: while a site restarts, is restored or
  updated, visitors wait. Two processes never share one SQLite file. A request
  that still meets a stopped site is tried once more.
- The rollout stops at the first site that is not well, and not after several.
- Building away from the server (4.7) is a GitHub workflow in both repositories
  and `deploy/send-build.sh` for any other machine. The workflows are started by
  hand and have not been run yet.
- The platform switches its own version with a script outside of itself
  (`deploy/switch-platform.sh`), the edge last.
- Found on the way: a visitor who came in the middle of a restore could start
  the site on half of its files.

**Done when:** restarting any part of the platform is something no visitor and
no site notices, and a broken build cannot reach more than one site.

## Phase 5: Selling

- [x] 5.1 **Plan editor:** names, prices, limits, features, order and
  visibility, in the panel. Existing subscribers keep the version of the plan
  they bought unless moved.
- [x] 5.2 New limits that match the product: storage, bandwidth, memory,
  staging sites, backup retention, team size, and which apps are included.
  The current plans describe a blog; the CMS now has stores, courses, booking
  and more.
- [x] 5.3 Invoices and payments recorded from the webhooks, with PDF download
  and tax details for the customer.
- [x] 5.4 **Revenue screen:** monthly recurring revenue from paid
  subscriptions only, new, upgraded, downgraded and lost, trial conversion,
  and revenue per plan.
- [x] 5.5 Coupons, trial extensions, and extras (more storage, more emails, an
  additional site).
- [x] 5.6 **Themes by plan:** which paid themes a plan includes, installed
  from the panel with updates. A theme bought on vuuut.com unlocks here.
- [x] 5.7 Fair handling of overuse: warn, offer the next plan, then limit.
  Never switch a site off without notice.
- [ ] 5.8 Test every billing path from start to end with each provider's test
  mode: buy, renew, fail, recover, upgrade, downgrade, cancel, refund.
  **Partly done:** every one of these runs in the tests at all four providers,
  from the button to the signed message to the site, against a stand-in for
  their APIs. **Still to do:** the same with a real account in each provider's
  test mode, Polar first.

**What changed while building it:**

- A plan is stored in versions. A site points at the version it was sold, and
  an old price at a provider still leads to its plan. Changing only a name, the
  order or the visibility makes no new version.
- An extra has its own table and its own subscription. It can end or go unpaid
  without the site's own subscription noticing.
- What comes in every month is counted from what the provider says a
  subscription costs, and each change is written down when it happens.
- Changing the plan now changes the running subscription at Stripe and Paddle
  as well. Before, a second one was started beside it.
- The front page had its prices written into the page. It shows the plans on
  sale now.

**Faults found on the way, all fixed:**

- In Chrome no payment page could be opened: the panel's own security policy
  stopped the step from a form to another site. Only a try in a real browser
  showed it.
- Paddle's checkout could not open at all, and cancelling there said the
  subscription had ended at once when it had not.
- Somebody who cancelled and came back was offered a new free trial, every
  time. Now it is the rest of the trial they are on, or none.
- After somebody started paying, their trial from us stayed open beside it.
- Money given back for a subscription that had ended made it count as running
  again (Gumroad).

## Phase 6: Accounts, support and API

Built 2026-12-26. How to use it is in INSTALL.md, in the three sections from
"Signing in, teams and staff" on.

- [x] 6.1 Two-step sign-in and passkeys. Required for staff.
  Authenticator app, ten recovery codes, passkeys (`pro_core::two_step`,
  `pro_web::two_step`). The panels have one script now, `/assets/passkey.js`,
  because a browser gives out a passkey to nothing else. An install on a local
  address never requires it.
- [x] 6.2 Teams: invite people to an account or to one site, with roles
  (owner, billing, developer, viewer). Transfer a site to someone else.
  Every customer handler names what it takes: `auth::account(…, Need::Work)`.
- [x] 6.3 Finer staff permissions than the three roles, and a reason asked for
  when staff open a customer's site. Seven areas, each open, look only or
  closed, checked by address in `auth::area_gate`.
- [x] 6.4 Help requests from inside the panel, with the site's version, plan
  and recent errors attached. Answers from the vuuut.com helpdesk shown
  first.
- [x] 6.5 Notices to all customers or a filtered group, and a public status
  page.
- [x] 6.6 **API and command line:** create, back up, restart and update sites;
  tokens with limited rights; webhooks for site events. One site can be brought
  to the newest version on its own now, also with a button.
- [x] 6.7 Emails for the full life of a customer: welcome, first steps, trial
  ending in advance, receipt, renewal notice, limit warnings, backup failed.
  Receipts only go out where the provider does not send its own (Stripe).
- [x] 6.8 Account deletion and data export by the customer.

## Phase 7: Opening the doors

- [x] 7.1 New home, pricing and feature pages in the vuuut.com style, stating
  only what is true. Prices and limits come from the plan editor.
- [x] 7.2 A first run that takes a new customer from sign-up to a finished
  site: choose a purpose, a theme, sample content and an address.
- [x] 7.3 Documentation for the panel on vuuut.com/docs. Eleven pages, written and
  checked in the theme repository of vuuut.com; not published there yet.
- [x] 7.4 Load test with a few hundred sleeping and fifty busy sites. Publish
  real numbers for how many sites one server holds. Numbers in INSTALL.md,
  measured on a laptop; to be repeated on the server.
- [x] 7.5 Security review of the edge, the agent, database access and
  one-click sign-in. Findings below.
- [ ] 7.6 Move to the final address (done 2026-12-27), then open sign-ups.
  What is left is in [opening-sign-ups.md](opening-sign-ups.md).

## Later

- More than one server, with sites moved between them from the panel. The
  agent in 4.1 is built with this in mind.
- A choice of region, and a CDN for images.
- Reseller accounts for agencies, under their own brand.
- One MySQL server shared by large sites.

---

## Decisions

1, 2 and 3 were answered on 2026-12-25. The rest have a default that is
followed unless the user says otherwise.

| # | Question | Default |
|---|---|---|
| 1 | Address for the panel and for customer sites | **Decided** (the separate domain is still to be bought): panel at `pro.vuuut.com`, demos at `*.demo.vuuut.com`, and customer sites on a **separate domain**. If one customer's site is reported for abuse, browsers and mail filters may flag the whole domain, and that must not be vuuut.com. |
| 2 | Where off-server backups go | **Decided:** Cloudflare R2, which charges nothing for downloads |
| 3 | May visitors enter a demo's admin? | **Decided:** yes, with a username and password shown on the demo, and strictly read-only: no creating, editing or deleting anything |
| 4 | Do plans include paid themes? | **Built as proposed, and can be changed per plan:** Starter none, Creator one, Business all. Giving all themes to every plan would sell more hosting and fewer themes. |
| 5 | Payment provider at launch | Polar, already used for the themes; it also handles sales tax |
| 6 | Server | A separate one for Pro before sign-ups open. The current 2-core server also runs vuuut.com. |
| 7 | Database per site | Stay with SQLite. It is simple to back up, copy and stage. |

## Notes for whoever builds this

- Every migration is written twice, for SQLite and MySQL, starting at `0008`;
  `pro-db/tests/schema_parity.rs` compares them.
- Limits added to `hostSettings` must also be added to
  `vuuut/crates/vuuut-db/src/limits.rs`, or the site ignores them.
- `Plan::host_settings` always writes an email limit, and an unset allowance
  becomes 5,000. The internal plan must leave the limit out.
- `console.rs` has 3,000 lines. Split it by section when the new shell
  arrives, instead of adding to it.
- The live server's source has edits that are not in this repository. Compare
  before copying anything over it.
- Full test runs at the end of a phase; the touched crates' tests per commit.

## Log

- 2026-12-25: plan written. File manager, FTP and SFTP dropped at the user's
  request; lists of what the owner and subscribers need added.
- 2026-12-25: phase 0 built and tested, except 0.10. On the branch
  `hosting-panel` in both `vuuut-pro` and `vuuut`: the two need each other, so
  build and update them together.
- 2026-12-25: the local install was started on it (`run/pro.json` now points at
  the current CMS build). Phase 1 started.
- 2026-12-25: phase 1 built and tested, on SQLite and MySQL, and gone through
  in a browser: a website, a theme demo, a copy, handing over, support sign-in,
  bulk actions. It needs the CMS of the same day. Not live. Next: phase 2.
- 2026-12-26: phase 2 built and tested, on SQLite and MySQL, and tried in a
  browser with real traffic and with a month of made-up history. Payments were
  tested with the providers' message formats, not with a real provider. Reading
  processor and memory was tried on a Mac only; Linux is next at the live
  update. Not live. Next: phase 3.
- 2026-12-26: phase 3 built and tested, on SQLite and MySQL, and gone through
  in a browser on both, in both dashboards: staging, restores and their undo,
  taking a site away and bringing it back from the file, a site from a real
  feed, the maintenance page, the password and the database page. Bringing a
  site from Ghost, WordPress and Substack was not tried against a real one from
  here; the importer has its own tests in the CMS. It needs the CMS of the same
  day. Not live. Next: phase 4.
- 2026-12-26: phase 4 built and tested. The three programs, the separate users,
  the limits, running out of memory, staged updates, the platform's own switch
  with a good and with a broken build, and the installer over an old single
  service were all tried on Ubuntu 24.04 with systemd, in a container, with the
  real CMS. HTTPS there was with a certificate made for the test, not one from
  Let's Encrypt. Not live. Next: phase 5. For 0.10, the live update, use
  `deploy/install.sh` with builds of both programs.
- 2026-12-26: two things asked for between the phases. **Backups** in the
  owner dashboard connects Cloudflare R2 or other S3 storage step by step,
  tries it before saving, shows how the copies are going site by site, and
  gives a recovery sheet to keep. Tried against a stand-in for the storage, not
  yet a real bucket. And a **search under the logo** in both dashboards: sites
  and their tabs ("halogen logs"), people, domains, screens, settings, themes.
- 2026-12-26: phase 5 built and tested on SQLite and MySQL, and gone through in
  a browser with a stand-in for Polar: plan editor, coupon, payment, upgrade,
  an extra, a theme from the shop, receipt, revenue, an app taken out of a plan,
  a slowed site. No real payment was made. It needs the CMS of the same day
  (`limitApps`). Not live. Next: phase 6.
- 2026-12-26: phase 6 built and tested on SQLite and MySQL, and gone through in
  Chrome with the real CMS: passkey and app sign-in, an invitation, a viewer's
  account, a request with real answers from vuuut.com, staff opening a site with
  a reason, a site given away, a notice, the status page, an account closed; and
  the API, a webhook and `vuuut-pro site …` against a real site. No email was
  really sent, passkeys were tried with Chrome's virtual device and not with a
  phone, and nothing of it is live. On the live server, staff are asked to set
  up two steps when they first sign in after the update. Next: phase 7.
- 2026-12-26: phase 7 built, without 7.6. Also asked for on the way: seven
  entries in the owner's rail with the rest as cards under **Modules**,
  settings in groups, the bars of the CMS over modules, settings and a site's
  page, dashboards for owners and customers laid out like the CMS's, a page of
  its own for a customer's sites, and "customers" in place of "subscribers".
  In the CMS, a theme's demo now sets the starter post and About page aside.
  - **Load test.** It found two faults, both mended. In the CMS, SQLite counted
    its memory behind one lock, so eight visitors at once were served slower
    than one (15 pages a second, now 70). In the platform, every request opened
    a connection to see whether the site listens, and one that was slow to
    answer was taken for broken and started again, which failed up to 28% of
    the requests under load. New hosted sites now keep pages in memory.
  - **Security review.** Mended: behind a proxy a visitor could choose the
    address they are seen at, and so get past blocked addresses and the count
    of attempts; slow connections were never closed; the panel did not ask
    browsers to stay on HTTPS; the database view showed secrets kept inside
    documents and some keys, and let them be guessed at by searching; the
    header with the platform's secret was passed on from outside. Looked at and
    left: the sign-in links (one use, one minute, noted), the origin checks,
    webhooks to private addresses, and the agent's socket, which only the
    platform's own user can open. The edge and the panel are trusted by the
    agent alike, so a hole in the edge would reach the sites; giving the edge a
    smaller set of questions is a step for later.
  Nothing is live. Next: 7.6 and 0.10, the live update, both on the owner's word.
- 2026-12-27: **live at pro.vuuut.com**, installed fresh with `deploy/install.sh`
  in `/opt/vuuut-pro`. Site addresses are `*.sites.vuuut.com` until the separate
  domain is bought, demos `*.demo.vuuut.com`. vuuut.com stays a standalone site
  behind it (`passthrough`). The old platform at pro.dripthemes.com and its
  seven sites were deleted, as the owner asked. Checked there: certificates, a
  plain site, the Halogen demo, a staged update. Sign-ups are closed. Next:
  email, Polar, R2, the domain for customer sites, then open sign-ups.
- 2026-12-28: **with or without `www`**: each domain has a setting for which of
  the two is the main address, and the other one leads to it. Both are connected
  together, count as one domain of the plan, and the chosen one takes over when
  its DNS is found. On the site's Domains tab, the domain's own page, the
  console and the API (`crates/pro-web/src/www.rs`, `domains.takes_over`).
