# Privacy Policy

Effective and last updated: 9 December 2026

This policy explains what personal data is processed when you use the Hangar desktop app ("the app") and the Hangar website ("the site"), for what purpose, and which rights you have. Hangar is built so that your work stays on your computer. In short:

- The app sends nothing to us until you have finished its first setup, where you choose what it may send. Everything is off unless you turn it on.
- Every event the app sends is listed in a log on your computer.
- The app checks GitHub for updates, also before setup is finished, unless you turn that off.
- The site counts page views without cookies, without storing anything in your browser and without storing your IP address.
- Hangar has no user accounts. You never sign up or sign in to use it.

## 1. Who is responsible

The controller under the EU General Data Protection Regulation (GDPR) is Leo Grigutsch (clayk).

Contact:\
Leo Grigutsch (clayk)\
c/o Online-Impressum 6337\
Europaring 90\
53757 Sankt Augustin\
Germany\
Email: [contact@clayk.me](mailto:contact@clayk.me)

(This is a service address for mail and legal correspondence, not a home or office address.)

See also the [Impressum](https://mein.online-impressum.de/clayk/).

## 2. Data that stays on your computer

The app keeps its settings, your games and places, agent activity and its logs in its data folder (`%LOCALAPPDATA%\Hangar` on Windows, `~/Library/Application Support/Hangar` on macOS). Roblox Open Cloud API keys you add are stored in Windows Credential Manager or the macOS login Keychain, never in plain files, and are never shown to coding agents. None of this is sent to us or to anyone else. You can open the data folder from Settings > About and delete it at any time.

The Studio bridge and Hangar's MCP server talk to Roblox Studio and to your coding agents only on your own computer (localhost).

## 3. What the app can send

The last step of the setup on first launch shows three options, and Settings > Privacy has the same three at any time. All three are off until you turn them on. Nothing is sent before you have finished the setup. Turning an option off stops sending at once and discards anything still queued.

**Daily count.** At most once a day while the app runs, it sends one event so we can tell how many installs are active. It consists of: the app version, the time, whether this is the install's first count, its first this week and its first this month, and whether the install is up to a week, up to a month or more than a month old. It contains no install ID. Each count carries a new random number that is never stored, so counts cannot be linked to each other or to an install. To know when to count, the app keeps the first and the last day it was counted in `count.json` in its data folder; turning the option off deletes that file.

**Usage data** consists of: the app version, the Windows build (none on macOS), whether it is a debug or release build, whether beta updates are on, which pages of the app you open, and the type or count of certain actions. Examples: that a place was added and which sync tool it uses, that a coding agent connected and whether it was Claude Code, Codex or another client, which kind of Open Cloud action ran, and how many Studio changes were reverted.

**Crash reports** consist of: the kind of crash, which part of the app crashed, the app version, and where in the source code of Hangar and the libraries it is built with it happened, with the function names involved. File paths outside that source code are removed, and an error message is left out entirely if it looks like it could contain a path, a name or an identifier.

**Never sent:** the names of your games, places or experiences; place, universe, group or user IDs; file paths on your computer; your code, Studio output or anything you or an agent wrote; API keys or tokens; your name, email address or Roblox account. Crash messages are filtered to remove these, as described above.

**Identifier.** When you first turn on usage data or crash reports, the app creates a random install ID and stores it in `telemetry.json` in its data folder. It is not derived from your device, your accounts or anything else about you, and it is deleted when you turn both off. The daily count does not use it.

**Transparency.** Every event the app actually sends is recorded in `logs/telemetry.log` in the data folder. Settings > Privacy > See what's sent opens it.

**Purpose and legal basis.** We use the daily count to know how many people use Hangar and which versions are in use, usage data to learn which features are used, and crash reports to find and fix crashes. The legal basis is your consent (Art. 6(1)(a) GDPR; for the files the app keeps on your computer for this, § 25(1) TDDDG). You can withdraw it at any time in Settings > Privacy, with effect for the future.

**Recipient.** The data is processed on our behalf by PostHog (PostHog Inc., USA) under a data processing agreement (Art. 28 GDPR) and stored in PostHog's EU Cloud in Frankfurt, Germany. Events are processed without user profiles. PostHog discards your IP address when an event arrives and does not use it to determine your location. Where PostHog accesses data from outside the EU or EEA, the transfer is safeguarded by the EU Standard Contractual Clauses.

**Retention.** Daily counts, usage data and crash reports are kept for one year. PostHog then deletes them in batches, so deletion can take some time after that.

## 4. Connections the app makes for its features

These connections go directly from your computer, from the app or its MCP server, to the service named. We do not receive the data. Update checks, for Hangar (unless you turn them off) and for linked skills, run on their own; everything else happens only when you or a coding agent you connected start it.

- **Update checks.** Shortly after the app starts (also before setup is finished) and every six hours after that, it asks GitHub for the latest Hangar release. It downloads an update only when you choose to install it. You can turn these checks off in Settings > About (Automatic update checks); the app then asks GitHub only when you click Check for updates. Like any request over the internet, this transmits your IP address and technical connection data to GitHub. The legal basis is our legitimate interest in providing secure, current software (Art. 6(1)(f) GDPR). GitHub, Inc. (USA) is certified under the EU-U.S. Data Privacy Framework.
- **Rojo's plugin.** When you install the Rojo plugin in the settings, the app downloads Rojo's official plugin from GitHub. This transmits your IP address to GitHub.
- **Tools.** When you choose to install Rojo or a project's tools, the app opens a console that runs Rokit and Wally, and downloads Rokit's install script from GitHub when Rokit is missing. They transmit your IP address to the servers they download from, such as GitHub.
- **Type checks.** When a coding agent runs a type check, the app downloads Roblox's API definitions for luau-lsp from GitHub, at most once a week. This transmits your IP address to GitHub.
- **Roblox's docs.** When a coding agent looks up Roblox's engine reference, the app downloads those pages from Roblox's documentation site (create.roblox.com), each at most once a week. This transmits your IP address to Roblox.
- **Skills from GitHub.** When you import a skill from GitHub, the app contacts GitHub. It also checks skills linked to GitHub for updates on its own, when its window comes to the front or the Skills page opens, at most once an hour per skill. For private repositories it uses your GitHub CLI sign-in, whose token stays on your computer and is sent only to GitHub.
- **Names from Roblox.** When you add or re-check a key, the app asks Roblox's public games, users and groups APIs for the names of the experiences, user or group the key belongs to. This sends those IDs and your IP address to Roblox, but never the key. The app asks the same way when you type a universe ID into a game's settings, to check that the experience exists, and when an agent opens a place by its ID, to find its experience.
- **Creator Store.** When a coding agent searches Roblox's Creator Store or looks up an asset, Hangar's MCP server asks Roblox's public toolbox and thumbnail APIs. This sends the search words or asset IDs and your IP address to Roblox.
- **Roblox Open Cloud.** When you or a coding agent you connected starts an Open Cloud action, the app sends the request with your API key directly to Roblox. Roblox processes it under its own privacy policy.
- **Coding agents.** Hangar sends nothing to AI providers. Coding agents you connect, such as Claude Code or Codex, run under your own accounts with those providers, and what they send is governed by the providers' terms.

## 5. The website

**Hosting.** When you visit the site, our hosting provider, Netlify, Inc., 101 2nd Street, San Francisco, CA 94105, USA, processes technical data (IP address, date and time, the page requested, and your browser's user agent) to deliver the site and keep it secure. Netlify processes this data on our behalf (Art. 28 GDPR) and deletes the logs after a short period. The legal basis is our legitimate interest in operating a secure website (Art. 6(1)(f) GDPR). Netlify, Inc. is certified under the EU-U.S. Data Privacy Framework.

**Network.** The site's domain runs through Cloudflare, Inc., 101 Townsend Street, San Francisco, CA 94107, USA, in front of Netlify, to deliver the site quickly and protect it from attacks. Cloudflare processes the same technical data on our behalf (Art. 28 GDPR) and keeps it only briefly. Cloudflare also asks your browser to report connections to the site that fail (Network Error Logging); such a report contains the page address, the kind of error and your IP address. The legal basis is our legitimate interest in a fast and secure website (Art. 6(1)(f) GDPR). Cloudflare, Inc. is certified under the EU-U.S. Data Privacy Framework.

**Page view statistics.** Each page sends one request to PostHog in cookieless mode, with the page address, the referring page and your browser's user agent. Nothing is stored in or read from your browser's storage, and no cookies are set. To count visits, PostHog derives a temporary identifier from your IP address and user agent using a secret that changes every day; your IP address itself is not stored. From the user agent we see your browser, operating system and device type. We use this to understand which pages are read. The legal basis is our legitimate interest in improving the site (Art. 6(1)(f) GDPR). If your browser sends a Global Privacy Control or Do Not Track signal, the site does not count your visit. PostHog processes this data on our behalf under the agreement and safeguards described in section 3; it is stored in PostHog's EU Cloud in Frankfurt, Germany, kept for one year and then deleted in batches.

The site uses no advertising, no social media plugins and no other trackers. Its fonts are served from the site itself. Links to GitHub, for example to download Hangar, take you to GitHub, where GitHub's privacy policy applies.

## 6. Email

If you email us, we use your email address and message to answer you. The legal basis is our legitimate interest in answering (Art. 6(1)(f) GDPR), or Art. 6(1)(b) GDPR where it concerns a request from you. We delete the conversation once it is settled, unless the law requires us to keep it.

## 7. Children

Hangar is a tool for developers and is not directed at children. We do not knowingly collect personal information from children under 13. If you are under 16, please turn on the daily count, usage data or crash reports only with the permission of a parent or guardian. If you believe a child has sent us personal information, write to us and we will delete it.

## 8. Your rights

Under the GDPR you have the right to access your personal data (Art. 15), to have it corrected (Art. 16) or deleted (Art. 17), to restrict its processing (Art. 18) and to receive it in a portable format (Art. 20). Where processing is based on your consent, you can withdraw it at any time without affecting the lawfulness of processing before the withdrawal (Art. 7(3)).

**Right to object.** Where we rely on our legitimate interests (update checks, website hosting and its network, and page view statistics), you can object at any time on grounds relating to your particular situation (Art. 21). For update checks, turn off Automatic update checks in Settings > About. For the site, turn on Global Privacy Control or Do Not Track in your browser and the site will not count your visits, or write to us.

You do not have to provide any data: Hangar works fully with all three options off. We do not use automated decision-making or profiling.

Usage data and crash reports carry no name or contact detail, only the random install ID, so we cannot identify you from them. Under Art. 11(2) GDPR, the rights in Articles 15 to 20 then apply only if you give us that ID, which lets us find your data; you can find it in `telemetry.json` in the app's data folder while usage data or crash reports are on. Daily counts carry no ID at all, so we cannot find yours, and under Art. 11 GDPR those rights do not apply to them. Send requests to [contact@clayk.me](mailto:contact@clayk.me).

You also have the right to lodge a complaint with a data protection supervisory authority, in particular in the EU member state where you live or work. The authority responsible for us is Die Landesbeauftragte für den Datenschutz Niedersachsen, Prinzenstraße 5, 30159 Hannover, Germany.

## 9. Security

Everything the app and the site send travels encrypted over HTTPS. API keys are kept in Windows Credential Manager or the macOS login Keychain and are never written to plain files or passed to coding agents.

## 10. Visitors from the US, including California

We do not sell or share personal information, as the California Consumer Privacy Act (CCPA, as amended by the CPRA) defines those terms, and do not use it for targeted advertising. No third party collects personal information about you across other sites or apps through Hangar or the site. The site treats a Global Privacy Control or Do Not Track signal as an opt-out and does not count the visit. The rights in section 8 (to know what we hold, to have it corrected or deleted) are open to everyone, wherever you live, and using them never changes how Hangar works for you.

## 11. Changes to this policy

We will update this policy when Hangar changes how it handles data. The date at the top shows when it last changed, the updated policy is posted on this page, and the release notes of the app version that brings a change will mention it.

## 12. Contact

For questions about privacy, write to [contact@clayk.me](mailto:contact@clayk.me) or to the postal address in section 1.
