import { useTranslation } from "react-i18next";
import { SIGNUP_CONFIG } from "@/lib/hub/api-views";
import { PLAN_TABLE } from "@/lib/hub/plan";
import "./copy";
import { LegalContact, LegalFootLink, LegalSection } from "./legal-kit";
import { DocumentHead, MailLink, PRIVACY_EMAIL, PublicLayout, usePageMeta } from "./page-kit";
import { SECURITY_PATH } from "./route";

/** When the notice last changed, as the page says it. */
export const PRIVACY_UPDATED = "2027-01-01";

/** How long droppen.app keeps a deleted account's address hash (droppen.app's `SIGNUP_CONFIG.deletion`). */
const DELETED_EMAIL_HOLD_DAYS = SIGNUP_CONFIG.deletion?.emailHoldDays ?? 0;

/** Within how many days copies in our hosting provider's edge logs expire (Railway Pro). */
export const PROVIDER_LOG_DAYS = 30;

/** How long an account that never verified its e-mail, and never added a device, lasts (the hub's sweep of unverified accounts). */
export const UNVERIFIED_ACCOUNT_DAYS = 7;

export default function PrivacyPage({ signedIn = false }: { signedIn?: boolean }) {
  const { t } = useTranslation();
  usePageMeta(t("Privacy notice — Droppen"));
  return (
    <PublicLayout testId="privacy" signedIn={signedIn}>
      <DocumentHead
        label={t("Privacy notice")}
        title={t("What we keep, and what we can't see.")}
        lead={t("Droppen is end-to-end encrypted, so there is little to tell: here is all of it.")}
        note={t("Last updated {{date}}", { date: PRIVACY_UPDATED })}
      />
      <LegalSection
        id="waitlist"
        label={t("Waitlist")}
        title={t("If you joined the waitlist")}
        left={{
          title: t("What we keep, and why"),
          items: [
            t("Your e-mail address, the plan you are waiting for (Free or Pro), the language of the page and when you joined."),
            t("We use them only to e-mail you an invite, or to tell you when sign-up or Pro opens. Nothing else is sent, and your address is never sold or used for marketing."),
            t("When you join, our servers do not write your IP address to our database or our own logs. They hold it in memory to limit abuse, for a day at most. Our hosting provider's edge logs do record the IP address and User-Agent of each request, for up to {{days}} days (see below).", { days: PROVIDER_LOG_DAYS }),
          ],
        }}
        right={{
          title: t("How long, and how to be taken off"),
          items: [
            t("Until you ask us to remove it, and never more than 12 months after you last joined: older entries are deleted automatically."),
            t("To be taken off, write to {{email}} from that address and we will delete it.", { email: PRIVACY_EMAIL }),
          ],
        }}
      />
      <LegalSection
        id="downloads"
        label={t("Downloads")}
        title={t("If you download Droppen")}
        left={{
          title: t("What we count"),
          items: [
            t("When you download Droppen from droppen.app, or run its install command, our servers add one to that day's count for that download: the macOS app, a Linux build or the install script."),
            t("That number is all we keep: one count per download per day, which says nothing about who downloaded."),
          ],
        }}
        right={{
          title: t("What we don't keep"),
          items: [
            t("For a download, our servers do not write your IP address to our database or our own logs, keep nothing else about your browser, and set no cookie. They hold it in memory to limit abuse: for a day at most, an hour for download counts."),
            t("Our hosting provider's edge logs do record the IP address and User-Agent of each request, downloads included, for up to {{days}} days (see below).", { days: PROVIDER_LOG_DAYS }),
          ],
        }}
      />
      <LegalSection
        id="account"
        label={t("Your account")}
        title={t("If you use Droppen")}
        lead={t("Your sessions and terminals are encrypted on your devices, and only your devices hold the keys. Our servers pass and keep what they cannot read.")}
        left={{
          title: t("What our servers can see"),
          items: [
            t("Your e-mail address, and when you sign in"),
            t("If you ask for a sign-in link: when it was asked for, sent and used, and the id of the device it added. This record holds no link, e-mail address, IP address or browser information, and is deleted 2 days after the link runs out"),
            t("Changes to how you sign in (what happened, when, from which device, and the passkey's name), and when each sign-in link was used. Your devices show the last 30 days; older entries are deleted when the next one is written, or with your account. For each device that joined we also keep how it first signed in, such as by a link or a QR code, until you delete your account"),
            t("Which of your devices are online, when they connect and from which IP address"),
            t("What kind of device each one is and which browser, as a short name such as “iPhone · Chrome” made from its User-Agent; Droppen itself does not keep the User-Agent, though our hosting provider's edge logs (for up to {{days}} days) and the web server in front of the Guangzhou relay do (see below)", { days: PROVIDER_LOG_DAYS }),
            t("How much data moves and when. What we store is padded to fixed sizes; live connections are not, so while our servers carry one they see its timing, its volume and the rhythm of typing in a terminal: roughly when you are working"),
            t("Your plan, and how much of it you use"),
          ],
        }}
        right={{
          title: t("What they cannot see"),
          items: [
            t("What is said in a session, or typed and shown in a terminal"),
            t("Session titles, folders, repositories and branches"),
            t("Model names, which AI tool you use, your AI accounts and their quotas"),
            t("The names of your devices, your files and their names"),
          ],
        }}
      >
        <LegalFootLink path={SECURITY_PATH} testId="privacy-security">
          {t("How the encryption works, in detail")}
        </LegalFootLink>
      </LegalSection>
      <LegalSection
        id="deletion"
        label={t("Deleting your account")}
        title={t("If you delete your account")}
        left={{
          title: t("What is deleted"),
          items: [
            t("You can delete your account yourself, in its settings. Deleting removes it from our live systems at once, and you cannot undo it."),
            t("Deleted with it: your devices, the devices that run AI you added, the encrypted copies of your sessions, your keys, your plan, your password and passkeys, and the records of verification mail and sign-in links sent to your address."),
            t("Your address also leaves the waitlist, if it was on it."),
          ],
        }}
        right={{
          title: t("What we keep, and for how long"),
          items: [
            t("For {{days}} days we keep a keyed hash of your e-mail address (never the address itself), and your account's and devices' random ids and public signing keys (which open nothing), so the same inbox cannot sign up again straight away and a returning device learns the account is gone.", { days: DELETED_EMAIL_HOLD_DAYS }),
            t("Copies in Railway's edge logs expire within {{days}} days. Lines with your IP address in the logs of the web servers in front of the Tokyo and Guangzhou relays are not removed with your account (see below). Copies in database backups expire on our database provider's backup schedule.", { days: PROVIDER_LOG_DAYS }),
          ],
        }}
      />
      <LegalSection
        id="processing"
        label={t("Providers and retention")}
        title={t("Who else handles it, and for how long")}
        lead={t("These services run parts of Droppen for us, or receive data when you use it. Like our servers, none of them holds a key to your end-to-end encrypted sessions. In a browser you also trust the page code, which Cloudflare builds and hosts for us: the security page explains the limits. Bark, if you set it up, gets its notifications unencrypted.")}
        left={{
          title: t("Our providers"),
          items: [
            t("Railway, in Singapore, hosts Droppen Hub and stores the encrypted pages of your sessions (backed by Tigris). Its edge logs record the IP address and User-Agent of each request to droppen.app, api.droppen.app and the relay it hosts, for up to {{days}} days.", { days: PROVIDER_LOG_DAYS }),
            t("PlanetScale runs our database (Postgres), in Singapore."),
            t("Droppen relays run on Railway (Singapore), Vultr (Tokyo) and Alibaba Cloud (Guangzhou, China). A relay sees both ends' IP addresses, your browser's User-Agent, your account's and devices' random ids, and the size and timing of what it carries, never the content. Signed-in devices and browsers regularly time their connection to every listed relay, so your IP address reaches all three, not only the one carrying your session; a device not signed in to an account does not contact them. The web server in front of the Tokyo relay keeps no access log. The one in front of the Guangzhou relay does, with the IP address and User-Agent of each connection. When a connection fails, either may also record its IP address in an error log; Tokyo's is kept for about two weeks."),
            t("Cloudflare hosts www.droppen.app and my.droppen.app (seeing each request's IP address and User-Agent), runs our DNS, sends and routes our e-mail, and runs one of the STUN servers for direct connections (Google runs the other: a STUN server sees your device's public IP address)."),
            t("GitHub hosts the files you download: the download buttons and the install script fetch them from GitHub, which sees your IP address and User-Agent. The Mac app and the AppImage also check GitHub for updates."),
            t("Browser notifications go from your own device straight to your browser's push service (Apple, Google, Microsoft or Mozilla), encrypted for that browser. If you set up Bark, they also go to Bark's server, which can read them. Neither passes through our servers."),
          ],
        }}
        right={{
          title: t("How long we keep it"),
          items: [
            t("The encrypted copies of your sessions: the last {{free}} days on Free and {{pro}} on Pro. Each copy holds recent sessions started through Droppen (including command output and any file contents or diffs shown in them), the session list and device status (such as its name, system and versions, some settings, and your AI accounts' names, e-mail addresses and quotas); interactive terminals are end-to-end encrypted too, but no copy of them is kept. Droppen has no key to open these copies, and there is currently no switch to turn this off: if you do not want a device's sessions copied, do not add it to an account. To stop, open Settings → Access → Droppen → Disconnect this device on that device, where you can also delete its encrypted copy on Droppen Hub. Your account's plan page shows the number that applies to you. A device offline for longer than that has its copy deleted.", {
              free: PLAN_TABLE.free!.retentionDays,
              pro: PLAN_TABLE.pro!.retentionDays,
            }),
            t("When you show a QR code that lets a phone join, we keep a record of it: a keyed digest of the value made from the code's secret, which of your devices showed it, the times, and the id of the device that registered with it. It holds no secret, IP address or browser information, is deleted automatically 2 days after the code runs out, and goes with your account if you delete that. If that device joins your account, its own record keeps that it first signed in by a QR code until you delete your account, even after you remove the device."),
            t("An account whose e-mail address was never verified, and that never added a device, is deleted after {{days}} days.", { days: UNVERIFIED_ACCOUNT_DAYS }),
          ],
        }}
      />
      <LegalContact label={t("Contact")}>
        <p className="text-sm leading-6 text-muted">
          {t("Questions, or a request about your data:")} <MailLink email={PRIVACY_EMAIL} testId="privacy-email" />
        </p>
      </LegalContact>
    </PublicLayout>
  );
}
