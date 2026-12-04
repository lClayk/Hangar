# Privacy Policy

Last updated: 4 December 2026

This policy explains what personal data is processed when you use the Hangar desktop app ("the app") and the Hangar website ("the site"), for what purpose, and which rights you have. Hangar is built so that your work stays on your computer. In short:

- The app sends nothing to us until you have finished its first setup, where you choose what it may send.
- A daily count of active installs, without any ID, is on by default. You can turn it off there before anything is sent.
- Usage data and crash reports are off unless you turn them on.
- Every event the app sends is listed in a log on your computer.
- The site counts page views without cookies and without storing your IP address.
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

The last step of the setup on first launch shows three options, and Settings > Privacy has the same three at any time. The daily count is on by default; usage data and crash reports are off. Nothing is sent before you have finished the setup. Turning an option off stops sending at once and discards anything not yet sent.

**Daily count.** At most once a day while the app runs, it sends one event so we can tell how many installs are active. It consists of: the app version, the time, whether this is the install's first count, its first this week and its first this month, and whether the install is up to a week, up to a month or more than a month old. It contains no install ID: our analytics provider requires an identifier on every event, so the app makes a new random one each time and never stores or reuses it. We cannot link one day's count to another's. To know when to count, the app keeps the first and the last day it was counted in `count.json` in its data folder; turning the option off deletes that file.

**Usage data** consists of: the app version, the Windows build (none on macOS), whether beta updates are on, which pages of the app you open, and the type or count of certain actions. Examples: that a place was added and which sync tool it uses, that a coding agent connected and whether it was Claude Code, Codex or another client, which kind of Open Cloud action ran, and how many Studio changes were reverted.

**Crash reports** consist of: the kind of crash, which part of the app crashed, the app version, and where in Hangar's own source code it happened, with the function names involved. File paths outside Hangar's source code are removed, and an error message is left out entirely if it could contain a path, a name or an identifier.

**Never sent:** the names of your games, places or experiences; place, universe, group or user IDs; file paths on your computer; your code, Studio output or anything you or an agent wrote; API keys or tokens; your name, email address or Roblox account.

**Identifier.** When you first turn on usage data or crash reports, the app creates a random install ID and stores it in `telemetry.json` in its data folder. It is not derived from your device, your accounts or anything else about you, and it is deleted when you turn both off. The daily count does not use it. Events are processed without user profiles. Your IP address is discarded on receipt and is not used to determine your location.

**Transparency.** Every event the app actually sends is recorded in `logs/telemetry.log` in the data folder. Settings > Privacy > See what's sent opens it.

**Purpose and legal basis.** We use usage data to learn which features are used, and crash reports to find and fix crashes. The legal basis for both is your consent (Art. 6(1)(a) GDPR). You can withdraw it at any time in Settings > Privacy, with effect for the future. We use the daily count to know how many people use Hangar and which versions are in use. As far as personal data is processed for it, such as your IP address while the event is transmitted, the legal basis is our legitimate interest in these statistics (Art. 6(1)(f) GDPR). You can object at any time by turning the option off.

**Recipient.** The data is processed on our behalf by PostHog (PostHog Inc., USA) under a data processing agreement (Art. 28 GDPR) and stored in PostHog's EU Cloud in Frankfurt, Germany. Where PostHog accesses data from outside the EU or EEA, the transfer is safeguarded by the EU Standard Contractual Clauses.

**Retention.** Daily counts, usage data and crash reports are kept for one year and then deleted. PostHog removes expired data within about two months after that.

## 4. Connections the app makes for its features

These connections go directly from your computer to the service named. We do not receive the data.

- **Update checks.** When the app starts and every six hours after that, it asks GitHub for the latest Hangar release, and it downloads an update only when you choose to install it. Like any request over the internet, this transmits your IP address and technical connection data to GitHub. The legal basis is our legitimate interest in providing secure, current software (Art. 6(1)(f) GDPR). GitHub, Inc. (USA) is certified under the EU-U.S. Data Privacy Framework.
- **Rojo's plugin.** When you install the Rojo plugin in the settings, the app downloads Rojo's official plugin from GitHub. This transmits your IP address to GitHub.
- **Tools.** When you choose to install Rojo or a project's tools, the app opens a console that runs Rokit and Wally, and downloads Rokit's install script from GitHub when Rokit is missing. They transmit your IP address to the servers they download from, such as GitHub.
- **Skills from GitHub.** When you import a skill from GitHub or the app checks a linked skill for updates (at most once an hour per skill), it contacts GitHub. For private repositories it uses your GitHub CLI sign-in, whose token stays on your computer and is sent only to GitHub.
- **Roblox Open Cloud.** When you or a coding agent you connected starts an Open Cloud action, the app sends the request with your API key directly to Roblox. Roblox processes it under its own privacy policy.
- **Coding agents.** Hangar sends nothing to AI providers. Coding agents you connect, such as Claude Code or Codex, run under your own accounts with those providers, and what they send is governed by the providers' terms.

## 5. The website

**Hosting.** When you visit the site, our hosting provider, GitHub, Inc., 88 Colin P. Kelly Jr. Street, San Francisco, CA 94107, USA (GitHub Pages), processes technical data (IP address, date and time, the page requested, and your browser's user agent) to deliver the site and keep it secure. The legal basis is our legitimate interest in operating a secure website (Art. 6(1)(f) GDPR). GitHub keeps these logs under its own privacy statement, and we have no access to them. GitHub, Inc. is certified under the EU-U.S. Data Privacy Framework.

**Page view statistics.** We count page views with PostHog in cookieless mode. No cookies or similar technologies are stored in or read from your browser. To count visits, PostHog derives a temporary identifier from your IP address and browser information using a secret that changes every day; your IP address itself is not stored. We receive the page visited, the referring page, and your browser, operating system, device type and screen size. We use this to understand which pages are read. The legal basis is our legitimate interest in improving the site (Art. 6(1)(f) GDPR). The data is stored in PostHog's EU Cloud in Frankfurt, Germany, kept for one year and then deleted.

The site uses no advertising, no social media plugins and no other trackers. Its fonts are served from the site itself. Links to GitHub, for example to download Hangar, take you to GitHub, where GitHub's privacy policy applies.

## 6. Children

Hangar is a tool for developers and is not directed at children. If you are under 16, please turn on usage data or crash reports only with the permission of a parent or guardian.

## 7. Your rights

Under the GDPR you have the right to access your personal data (Art. 15), to have it corrected (Art. 16) or deleted (Art. 17), to restrict its processing (Art. 18), to receive it in a portable format (Art. 20), and to object to processing based on legitimate interests (Art. 21). Where processing is based on your consent, you can withdraw it at any time without affecting the lawfulness of processing before the withdrawal (Art. 7(3)).

Because usage data and crash reports are anonymous, we cannot find the data that belongs to you unless you give us your install ID, which you can find in `telemetry.json` in the app's data folder while usage data or crash reports are on. Daily counts carry no such ID, so we cannot find yours. Send requests to [contact@clayk.me](mailto:contact@clayk.me).

You also have the right to lodge a complaint with a data protection supervisory authority, in particular in the EU member state where you live or work.

## 8. Security

Everything the app and the site send travels encrypted over HTTPS. API keys are kept in Windows Credential Manager or the macOS login Keychain and are never written to plain files or passed to coding agents.

## 9. Changes to this policy

We will update this policy when Hangar changes how it handles data. The date at the top shows when it last changed, and the release notes of the app version that brings a change will mention it.

## 10. Contact

For questions about privacy, write to [contact@clayk.me](mailto:contact@clayk.me) or to the postal address in section 1.
