import { Fragment, type ReactNode } from "react";
import { useTranslation } from "react-i18next";
import { ArrowRightIcon, CalendarDotsIcon, ChatCircleDotsIcon, FolderOpenIcon, LaptopIcon, ListChecksIcon, PlusSquareIcon } from "@phosphor-icons/react";
import { appHost } from "@/lib/hub/hosts";
import { cn } from "@/lib/cn";
import "./copy";
import type { SignupMode } from "@/lib/hub/api";
import type { LatestRelease } from "@/lib/hub/releases";
import { browserHints, detectKind, type EnvironmentHints, type HeroOffer, heroOffer, useBrowserCpu } from "./detect";
import { type Availability, AVAILABILITY, downloadHref, type DownloadOs, INSTALL_COMMAND, RELEASES_URL } from "./get-droppen";
import { ArrowLink, ButtonLink, CommandLine, FaqAccordion, PublicLayout, Section, SectionBody, SectionHead, SOURCE_URL, SUBHEAD, TextLink, usePageMeta } from "./page-kit";
import { PLAN_NUMBERS, PRO_PRICE, gb, yearlySaving } from "./pricing-plans";
import { SupportedAgents } from "./agent-marks";
import { ProductTour } from "./product-tour";
import { DownloadButton, fileLink, LinuxTarballs, useLatestRelease } from "./release-files";
import { AppleMark } from "./brand-marks";
import { PlatformMenu } from "./platform-menu";
import { APP_PATH, DOWNLOAD_PATH, publicLink, PRICING_PATH, SECURITY_PATH, SIGN_UP_PATH, WAITLIST_HREF } from "./route";
import { NetworkFigure } from "./figures/network";
import { SIGNUP_COPY } from "./signup-copy";
import { KeyFigure } from "./figures/key";

function TabLink({ os, label, testId }: { os?: DownloadOs; label: string; testId: string }) {
  const href = downloadHref(os);
  return (
    <TextLink {...publicLink(href)} quiet nowrap data-testid={testId}>
      {label}
    </TextLink>
  );
}

function ReleaseLink({ release }: { release: LatestRelease | null | undefined }) {
  const { t } = useTranslation();
  return (
    <TextLink href={release?.releasesPage ?? RELEASES_URL} target="_blank" rel="noopener noreferrer" quiet nowrap data-testid="hero-release-link">
      {t("checksums and other files")}
    </TextLink>
  );
}

function Account({ signedIn, lead, signup }: { signedIn: boolean; lead: boolean; signup: SignupMode }) {
  const { t } = useTranslation();
  const variant = lead ? "primary" : "secondary";
  const closed = signup === "closed";
  if (signedIn) {
    return (
      <>
        <ButtonLink variant={variant} {...publicLink(APP_PATH)}>
          {t("Open app")}
        </ButtonLink>
        {lead && (
          <ButtonLink variant="secondary" href="#tour">
            {t("How it works")}
          </ButtonLink>
        )}
      </>
    );
  }
  return (
    <ButtonLink variant={variant} {...publicLink(closed ? WAITLIST_HREF : SIGN_UP_PATH)}>
      {t(SIGNUP_COPY[signup].freeCta)}
    </ButtonLink>
  );
}

const row = "flex flex-wrap items-center justify-center gap-3";
const small = "font-mono text-xs leading-5 text-muted";

export function HeroGet({
  offer,
  signedIn,
  availability,
  release,
  cpu,
  signup = "open",
}: {
  offer: HeroOffer;
  signedIn: boolean;
  availability: Availability;
  release: LatestRelease | null | undefined;
  cpu: string | null;
  signup?: SignupMode;
}) {
  const { t } = useTranslation();
  const closed = signup === "closed";
  const dmg = release?.files.macos;
  return (
    <div data-testid="hero-get" data-offer={offer} className="mt-4 flex w-full flex-col items-center gap-3 [&_a]:shrink-0 [&_button]:shrink-0">
      {offer === "mac" && (
        <div className={row}>
          <DownloadButton
            file={dmg}
            mark={<AppleMark className="size-4 shrink-0" />}
            testId="hero-download"
            label={t("Download for Mac")}
            fallback={publicLink(downloadHref("macos-app"))}
            menu={(anchor) => <PlatformMenu anchor={anchor} />}
          />
          <Account signedIn={signedIn} lead={false} signup={signup} />
        </div>
      )}
      {offer === "linux" && (
        <>
          <div className="flex max-w-[36rem] flex-col gap-2">
            <CommandLine command={INSTALL_COMMAND} testId="hero-install-command" primaryCopy />
            <p className={small}>
              {t("Installs Droppen with no account, starts it and opens its page. To join your account in the same step, use a one-time code:")}{" "}
              <TabLink os="linux" label={t("how")} testId="hero-linux-tab" /> · <ReleaseLink release={release} />
            </p>
            <p className={small} data-testid="hero-linux-local-password">
              {t("The install script asks you to set a local password for this computer's page (separate from a Droppen account).")}
            </p>
            <p className={small} data-testid="hero-linux-desktop">
              {t("Linux desktop (AppImage and .deb):")}{" "}
              <TextLink href={release?.releasesPage ?? RELEASES_URL} target="_blank" rel="noopener noreferrer" quiet>
                {t("download from the latest release")}
              </TextLink>
            </p>
            <LinuxTarballs release={release} cpu={cpu} testId="hero-tarballs" />
          </div>
          <div className={row}>
            <Account signedIn={signedIn} lead={false} signup={signup} />
          </div>
        </>
      )}
      {offer === "windows" && (
        <div data-testid="hero-windows" className="flex flex-wrap items-center gap-3">
          <ArrowLink
            variant="primary"
            {...publicLink(signedIn ? APP_PATH : closed ? WAITLIST_HREF : SIGN_UP_PATH)}
            data-testid="hero-web-signup"
          >
            {signedIn ? t("Open web app") : closed ? t("Join the waitlist") : t("Sign up on the web")}
          </ArrowLink>
          <ArrowLink {...publicLink(downloadHref("macos-app"))} data-testid="hero-mac-tab">
            {t("Droppen for Mac")}
          </ArrowLink>
          <ArrowLink {...publicLink(downloadHref("linux"))} data-testid="hero-linux-tab">
            {t("Run Droppen on a Linux server")}
          </ArrowLink>
        </div>
      )}
      {offer === "phone" && (
        <>
          <div className={row}>
            <Account signedIn={signedIn} lead signup={signup} />
          </div>
          <p data-testid="hero-phone" className="max-w-[34em] text-sm leading-6 text-muted max-md:max-w-[24em]">
            {t("On your phone, Droppen works in the browser. Open {{app}} and add it to your home screen. Your AI runs on a Mac or a Linux device where Droppen is installed.", { app: appHost() })}{" "}
            <TabLink os="mobile" label={t("how to set it up")} testId="hero-mobile-tab" />
          </p>
        </>
      )}
      {offer === "all" && (
        <>
          <div className={row}>
            <Account signedIn={signedIn} lead signup={signup} />
          </div>
          <p data-testid="hero-all" className={small}>
            {t("Get Droppen:")}{" "}
            {availability.app ? (
              <TextLink {...(dmg ? fileLink(dmg) : publicLink(downloadHref("macos-app")))} quiet nowrap data-testid="hero-download">
                {t("Download for Mac")}
              </TextLink>
            ) : (
              <TabLink os="macos-app" label={t("Droppen for Mac")} testId="hero-mac-tab" />
            )}{" "}
            · <TabLink os="linux" label={t("Linux server")} testId="hero-linux-tab" /> · <TabLink os="windows" label={t("Windows")} testId="hero-windows-tab" /> ·{" "}
            <TabLink os="mobile" label={t("Phone / tablet")} testId="hero-mobile-tab" />
          </p>
        </>
      )}
    </div>
  );
}

function keepPhraseTogether(text: string, phrase: string): ReactNode {
  const parts = text.split(phrase);
  if (parts.length === 1) return text;
  return parts.map((part, i) => (
    <Fragment key={i}>
      {i > 0 && <span className="whitespace-nowrap">{phrase}</span>}
      {part}
    </Fragment>
  ));
}

function Hero({
  signedIn,
  signup,
  offer,
  availability,
  release,
  cpu,
}: {
  signedIn: boolean;
  signup: SignupMode;
  offer: HeroOffer;
  availability: Availability;
  release: LatestRelease | null | undefined;
  cpu: string | null;
}) {
  const { t } = useTranslation();
  const copy = SIGNUP_COPY[signup];
  return (
    <div className="relative mx-auto flex min-h-[40rem] w-full items-center px-6 py-16 max-md:min-h-0 max-md:px-4 max-md:py-14">
      <div className="mx-auto flex w-full max-w-[46rem] flex-col items-center text-center">
        <h1 className="mb-6 max-w-[16em] text-5xl leading-display font-semibold tracking-tighter text-balance text-fg cjk-wrap cjk-keep max-md:mb-4 max-md:max-w-[14em] max-md:text-3xl max-md:leading-display">
          {keepPhraseTogether(t("Drive Claude Code, Codex, and other coding agents from your phone."), "Claude Code")}
        </h1>
        <p className="max-w-[38em] leading-6 text-pretty text-muted [overflow-wrap:anywhere] cjk-wrap md:cjk-keep max-md:max-w-[26em] max-md:text-sm max-md:leading-6">
          {keepPhraseTogether(
            t("Your agents keep running on your own Mac or Linux machine, headless servers included. Works in any browser, with API keys and custom gateways. End-to-end encrypted."),
            "End-to-end encrypted.",
          )}
        </p>
        <div className="flex w-full items-center justify-center">
          <div className="flex w-full flex-col items-center text-center">
            <HeroGet offer={offer} signedIn={signedIn} availability={availability} release={release} cpu={cpu} signup={signup} />
            {!signedIn && copy.heroNote && copy.waitlistLabel && (
              <p className="mt-3 font-mono text-xs text-muted">
                {t(copy.heroNote)}{" "}
                <TextLink {...publicLink(WAITLIST_HREF)} nowrap data-testid="hero-waitlist">
                  {t(copy.waitlistLabel)}
                </TextLink>
              </p>
            )}
          </div>
        </div>
        <SupportedAgents />
      </div>
    </div>
  );
}

function ProductShowcase() {
  const { t } = useTranslation();
  return (
    <Section id="tour">
      <SectionBody className="pt-16 max-md:pt-12">
        <div className="mx-6 max-md:mx-4 [--tour-picture:max(22rem,calc(100vh-19.5rem))] [--tour-picture:max(22rem,calc(100svh-19.5rem))]">
          <ProductTour
            screens={[
              {
                value: "sessions",
                title: t("See what needs you, across computers."),
                body: t("Connect Mac and Linux computers to one account. Sessions that are asking, unread, or still running appear together in one list. Open a computer to see all of its sessions."),
                shot: "app-session",
                alt: t("Droppen on a Mac: a list of Claude Code and Codex sessions, and a session waiting for an answer"),
                device: "app",
              },
              {
                value: "split",
                title: t("Code on the left, terminal on the right."),
                body: t("Run an AI session and a terminal side by side. See code changes, test logs, and command output in one window. You do not have to switch applications."),
                shot: "app-split",
                alt: t("Droppen with three panes: two sessions and a terminal"),
                device: "app",
              },
              {
                value: "phone",
                title: t("Leave the computer, take over on your phone."),
                body: t("Open {{app}} in a mobile browser. Sessions sync at once, and the ones waiting for you come first under “needs you”.", { app: appHost() }),
                shots: ["phone-needs-you", "phone-session"],
                alt: t("Droppen on a phone: what needs you, and a session's question"),
                device: "phones",
              },
            ]}
          />
        </div>
      </SectionBody>
    </Section>
  );
}

function Features() {
  const { t } = useTranslation();
  const { free, pro } = PLAN_NUMBERS;
  const items = [
    { icon: ListChecksIcon, title: t("One list of what needs you"), body: t("Sessions that are asking, unread or still running, from every computer, in one list. Open a computer to see all of its sessions.") },
    { icon: ChatCircleDotsIcon, title: t("Answer questions and approve actions"), body: t("Add instructions while an agent works, or stop it. Claude Code asks before most commands, and can ask you questions; by default (acceptEdits), project file edits apply without asking — pick “default” to approve those too. Codex runs commands and edits in its workspace sandbox without asking, and only asks for some MCP tools. Other agents ask when they choose to.") },
    {
      icon: LaptopIcon,
      title: t("Read offline"),
      body: t("While your computer is online, it saves an encrypted copy of the recent sessions you started through Droppen to Droppen Hub, which has no key to open it. When the computer is off or offline, you can still read the last {{free}} days ({{pro}} on Pro) on your phone.", { free: free.retentionDays, pro: pro.retentionDays }),
    },
    { icon: PlusSquareIcon, title: t("Start a session from your phone"), body: t("Pick an agent, choose a computer and a folder, attach screenshots, and start a task from your phone.") },
    { icon: FolderOpenIcon, title: t("Browse files and terminals"), body: t("Browse project folders on your computers, inspect code changes, and open a terminal on the computer, all from your phone's browser.") },
    { icon: CalendarDotsIcon, title: t("Scheduled tasks"), body: t("Set a schedule on a computer to run agent workflows, tests, or daily maintenance.") },
  ];
  return (
    <Section id="features">
      <SectionBody>
        <SectionHead compact title={t("What you can do from your phone.")} />
        <ul className="mx-6 grid overflow-hidden rounded-md border border-border max-md:mx-4 sm:grid-cols-2 lg:grid-cols-3">
          {items.map(({ icon: Icon, title, body }) => (
            <li
              key={title}
              className={cn(
                "flex flex-col gap-2.5 border-border px-6 py-7 max-md:px-4",
                "max-sm:border-b max-sm:last:border-b-0",
                "sm:max-lg:border-b sm:max-lg:[&:nth-child(2n)]:border-l sm:max-lg:[&:nth-last-child(-n+2)]:border-b-0",
                "lg:[&:nth-child(-n+3)]:border-b lg:[&:not(:nth-child(3n+1))]:border-l",
              )}
            >
              <div className="flex items-center gap-2.5">
                <Icon className="size-5 shrink-0 text-fg" />
                <h3 className="text-base leading-6 font-semibold text-balance text-fg cjk-wrap cjk-keep">{title}</h3>
              </div>
              <span className="text-sm leading-6 text-pretty text-muted">{body}</span>
            </li>
          ))}
        </ul>
      </SectionBody>
    </Section>
  );
}

function Network() {
  const { t } = useTranslation();
  return (
    <Section id="direct">
      <SectionBody>
        <SectionHead compact title={t("Connects through a relay at once, and switches to a direct path when your network allows.")} className="[&_h2]:cjk-keep" />
        <NetworkFigure />
      </SectionBody>
    </Section>
  );
}

type SecurityFact = { title: string; body: string; href?: string; external?: boolean; testId?: string };

function Security() {
  const { t } = useTranslation();
  const facts: SecurityFact[] = [
    {
      title: t("End-to-end encrypted"),
      body: t("Encrypted on your computer and decrypted only on your devices. Droppen Hub stores only encrypted copies. Droppen relays forward only encrypted data. Neither holds a key that can decrypt them."),
      href: SECURITY_PATH,
      testId: "landing-security",
    },
    {
      title: t("Only devices you approve can join"),
      body: t("A new phone or browser joins only when a device you already trust approves it, or with your recovery words, which take effect after 24 hours unless a trusted device approves or blocks them. Remove a lost device from another one: the keys it held are replaced, and it cannot read anything written once your computers have seen the removal."),
    },
    {
      title: t("Open-source client"),
      body: t("The droppen command-line program, the desktop app and the web app are open source under AGPL-3.0. Droppen Hub is not open source."),
      href: SOURCE_URL,
      external: true,
      testId: "landing-source",
    },
  ];
  return (
    <Section id="security">
      <SectionBody>
        <SectionHead compact title={t("Security and encryption")} />
        <KeyFigure />
        <ul className="mx-6 mt-12 grid gap-x-12 gap-y-14 max-md:mx-4 lg:grid-cols-3">
          {facts.map(({ title, body, href, external, testId }) => (
            <li key={title} className="flex flex-col gap-2.5">
              <h3 className={cn(SUBHEAD, "cjk-wrap cjk-keep")}>
                {href ? (
                  <TextLink {...(external ? { href, target: "_blank", rel: "noopener noreferrer" } : publicLink(href))} data-testid={testId}>
                    {title}
                  </TextLink>
                ) : (
                  title
                )}
              </h3>
              <span className="text-sm leading-6 text-pretty text-muted">{body}</span>
            </li>
          ))}
        </ul>
        <p className="mx-6 mt-10 border-t border-border pt-6 text-xs leading-5 text-pretty text-muted max-md:mx-4">
          {t("Droppen is in beta. Its encryption design has had internal security reviews, not an external audit. In a browser you trust the page code as it was loaded that time: that code can use your private keys, and could copy them out.")}
        </p>
      </SectionBody>
    </Section>
  );
}

function Plan({
  name,
  price,
  unit,
  note,
  points,
  cta,
  href,
}: {
  name: string;
  price: string;
  unit?: string;
  note?: string;
  points: string[];
  cta: string;
  href: string;
}) {
  return (
    <div className="flex min-w-0 flex-col px-6 py-7 max-md:px-4">
      <div className="flex items-center gap-2 text-sm font-semibold text-fg">
        {name}
      </div>
      <div className="mt-4 font-mono text-3xl leading-none font-medium tracking-tight text-fg tabular-nums">
        {price}
        {unit && <small className="ml-1 text-xs font-normal tracking-normal text-muted">{unit}</small>}
      </div>
      {note && <p className="mt-2 font-mono text-xs leading-5 text-muted">{note}</p>}
      <ul className="mt-5 flex flex-col gap-2">
        {points.map((point) => (
          <li key={point} className="flex gap-2 text-sm leading-6 text-muted">
            <span aria-hidden="true" className="font-semibold text-fg">·</span>
            <span>{point}</span>
          </li>
        ))}
      </ul>
      <a {...publicLink(href)} className="mt-5 inline-flex w-fit items-center gap-1.5 border-b border-border-strong pb-0.5 text-sm text-fg hover:border-fg">
        {cta}
        <ArrowRightIcon className="size-3.5" />
      </a>
    </div>
  );
}

function Pricing({ signedIn, signup }: { signedIn: boolean; signup: SignupMode }) {
  const { t } = useTranslation();
  const { free, pro } = PLAN_NUMBERS;
  const closed = signup === "closed";
  const freeHref = signedIn || closed ? PRICING_PATH : SIGN_UP_PATH;
  return (
    <Section id="pricing">
      <SectionBody>
        <SectionHead
          compact
          title={t("Pricing")}
          action={
            <a {...publicLink(PRICING_PATH)} className="inline-flex flex-none items-center gap-2 border-b border-border-strong pb-0.5 text-sm text-fg hover:border-fg">
              {t("Compare all plans")}
              <ArrowRightIcon className="size-4" />
            </a>
          }
        />
        <div className="mx-6 grid divide-y divide-border overflow-hidden rounded-md border border-border max-md:mx-4 lg:grid-cols-2 lg:divide-x lg:divide-y-0">
          <Plan
            name={t("Free")}
            price="$0"
            points={[t("{{n}} devices that run AI", { n: free.hosts }), t("{{devices}} devices, phones and browsers included", { devices: free.devices }), t("{{free}} days of offline access · {{gb}} GB relay", { free: free.retentionDays, gb: gb(free.transferBytes) })]}
            cta={signedIn || closed ? t("Compare all plans") : t(SIGNUP_COPY[signup].freeCta)}
            href={freeHref}
          />
          <Plan
            name="Pro"
            price={`$${PRO_PRICE.monthly}`}
            unit={t("USD / month")}
            note={t("Not on sale yet")}
            points={[
              t("{{pro}} devices that run AI · {{devices}} devices", { pro: pro.hosts, devices: pro.devices }),
              t("{{pro}} days of offline access · {{gb}} GB relay", { pro: pro.retentionDays, gb: gb(pro.transferBytes) }),
              t("Extra relay traffic billed by use once Pro opens"),
            ]}
            cta={t("Join the Pro waitlist")}
            href={WAITLIST_HREF}
          />
        </div>
        <p className="px-6 pt-4 font-mono text-xs text-muted max-md:px-4">
          {t("Planned yearly rate: ${{yearly}} a year, about {{saving}}% off · prices in US dollars", { yearly: PRO_PRICE.yearly, saving: yearlySaving() })}
        </p>
      </SectionBody>
    </Section>
  );
}

function Faq() {
  const { t } = useTranslation();
  const { free, pro } = PLAN_NUMBERS;
  const items = [
    {
      q: t("Do I have to keep my computer on?"),
      a: t("The computer must stay on to run tasks. You do not need to stay at your desk: while the computer is offline, your phone can still read the last {{free}} days ({{pro}} on Pro) of synced sessions. Sending prompts and using the terminal resume when it reconnects.", {
        free: free.retentionDays,
        pro: pro.retentionDays,
      }),
    },
    {
      q: t("Is there a Windows client?"),
      a: t("Droppen's web app runs in any Windows browser, but the AI must run on a Mac, Linux, or WSL 2 machine. A native Windows host client is planned."),
    },
    {
      q: t("Will my code be uploaded?"),
      a: t("Your repository is not uploaded. Your sessions are: once you sign in, the ones you started through Droppen, including recent ones from before you signed in, are encrypted on your computer and copied to Droppen Hub (along with your session list and device status, such as the device's name, system and versions, some settings, and your AI accounts' names, e-mail addresses and quotas) so your phone can read them while the computer is off. A copy holds your prompts, the agent's replies, command output, any file contents or diffs that appear, and the session's title and folder; interactive terminals are end-to-end encrypted too, but no copy of them is kept. It is kept for the last {{free}} days on Free, {{pro}} on Pro. Neither Droppen Hub nor the relays hold a key. There is currently no switch to turn this off: if you do not want a computer's sessions copied, do not add it to an account. To stop, open Settings → Access → Droppen → Disconnect this device on that computer, where you can also delete its encrypted copy on Droppen Hub. Without an account, Droppen contacts no Droppen service — though the desktop app checks GitHub for updates, and your agents still talk to their own providers.", {
        free: free.retentionDays,
        pro: pro.retentionDays,
      }),
    },
    {
      q: t("Is the free plan enough?"),
      a: t("If you have up to {{hosts}} computers that run AI and need {{free}} days of offline access, the free plan covers it. Pro is not on sale yet — join the waitlist if you will need more devices, {{pro}} days of offline access, or more relay traffic.", {
        hosts: free.hosts,
        free: free.retentionDays,
        pro: pro.retentionDays,
      }),
    },
  ];
  return (
    <Section id="faq">
      <SectionBody>
        <div className="mx-6 grid gap-8 pt-16 max-md:mx-4 max-md:gap-6 max-md:pt-14 lg:grid-cols-[minmax(0,0.45fr)_minmax(0,1fr)] lg:items-start lg:gap-16">
          <h2 className="text-2xl leading-8 font-semibold tracking-tight text-balance text-fg cjk-wrap md:cjk-keep max-md:text-xl">{t("FAQ")}</h2>
          <FaqAccordion
            items={items}
            testId="landing-faq"
            className="min-w-0"
            triggerClassName="px-6 py-5 max-md:px-4 max-md:py-4"
            panelClassName="mt-1 px-6 pb-5 max-md:px-4"
            answerClassName="max-w-[52ch] text-sm text-pretty"
          />
        </div>
      </SectionBody>
    </Section>
  );
}

function FinalCta({ signup }: { signup: SignupMode }) {
  const { t } = useTranslation();
  const closed = signup === "closed";
  return (
    <Section id="start" className="relative overflow-hidden">
      <div className="relative mx-auto w-full max-w-[46rem] px-6 py-20 text-center max-md:px-4 max-md:py-14">
        <h2 className="mx-auto max-w-[30em] text-3xl leading-tight font-semibold tracking-tight text-balance text-fg cjk-wrap md:cjk-keep max-md:text-2xl">
          {closed ? t("Sign-up is closed for now.") : t("Start free. Then install Droppen on your computer.")}
        </h2>
        <div className="mt-8 flex flex-wrap justify-center gap-3">
          <ArrowLink {...publicLink(closed ? WAITLIST_HREF : SIGN_UP_PATH)}>{t(SIGNUP_COPY[signup].freeCta)}</ArrowLink>
          <ArrowLink {...publicLink(DOWNLOAD_PATH)}>{t("Download Droppen")}</ArrowLink>
        </div>
        <p data-testid="start-local-login-note" className="mx-auto mt-5 max-w-[38em] text-xs leading-5 text-pretty text-muted">
          {t("The desktop app creates its own local login automatically and does not ask you to set a local password. A command-line install asks you to set a local password for that computer's page, separate from your Droppen account.")}
        </p>
      </div>
    </Section>
  );
}

export default function LandingPage({
  signedIn = false,
  availability = AVAILABILITY,
  hints,
  cpu,
  release,
  signup = "open",
}: {
  signedIn?: boolean;
  availability?: Availability;
  hints?: EnvironmentHints;
  cpu?: string | null;
  release?: LatestRelease | null;
  signup?: SignupMode;
}) {
  const { t } = useTranslation();
  usePageMeta(
    t("Droppen — Drive Claude Code, Codex, and other coding agents from your phone"),
    t("Your agents keep running on your own Mac or Linux machine, headless servers included. Works in any browser, with API keys and custom gateways. End-to-end encrypted, with an open-source client."),
  );
  const kind = detectKind(hints ?? browserHints() ?? { userAgent: "" });
  const offer = heroOffer(kind, availability);
  const needsRelease = offer === "mac" || offer === "linux" || offer === "all";
  const latest = useLatestRelease(release, needsRelease);
  const detectedCpu = useBrowserCpu({ ask: offer === "linux", cpu, hints });
  return (
    <PublicLayout testId="landing" signedIn={signedIn} home>
      <Hero signedIn={signedIn} signup={signup} offer={offer} availability={availability} release={latest} cpu={detectedCpu} />
      <ProductShowcase />
      <Features />
      <Network />
      <Security />
      <Pricing signedIn={signedIn} signup={signup} />
      <Faq />
      {!signedIn && <FinalCta signup={signup} />}
    </PublicLayout>
  );
}
