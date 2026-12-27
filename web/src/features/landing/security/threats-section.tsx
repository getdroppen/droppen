import { useTranslation } from "react-i18next";
import { Section } from "../page-kit";
import { Head, List, P, sectionLabel, sectionScroll, Table, Topic } from "./security";

export function ThreatsSection() {
  const { t } = useTranslation();
  const heads = [t("Who"), t("Can"), t("Cannot")];
  const rows = [
    [
      t("Droppen Hub, or whoever runs or compels it"),
      t("- **See the metadata in [[section 01|overview]]**\n- **Serve a modified page** on droppen.app itself, or through our GitHub or Cloudflare accounts, which build and host my.droppen.app (last row; [[7.1|t7-1]])\n- **Serve a modified installer** (droppen.app/install.sh comes from the Hub, and the release key it checks downloads with is written inside that script, so whoever replaces the script replaces the check; /.well-known/droppen-build comes from the same Hub and proves nothing against it; [[7.1|t7-1]])\n- **Point a download button at another file** (the buttons go through droppen.app/dl/…, which redirects to GitHub)\n- **Publish a signed release or update of their own**, if they also control our GitHub account and its release keys\n- **Refuse service**\n- **Delete data**\n- **Delay the newest records or chain entries**\n- **Analyse traffic**"),
      t("Through the protocol alone:\n- **decrypt content**\n- **forge commands** (only devices on the chain are admitted, and the first message asks for nothing)\n- **add a device of its own**\n- **slip in keys** (they are sender-authenticated and committed on the chain)\n- **forge or quietly change records** (signed heads)\n- **take over a device that runs AI with a new genesis** (it pinned the account key)\n- **change an installed desktop app or its updates from Droppen Hub** (the Mac app and the AppImage take updates from GitHub and check them against a key built into the app)"),
    ],
    [t("A Droppen relay"), t("- See **ids, IP addresses, and the sizes and timing** of the channels it carries\n- **Drop them**"), t("- **Read or change them**\n- **Splice two sessions together** (the prologue binds both ids)")],
    [t("The network, or a STUN server"), t("See **IP addresses, and the sizes and timing** of traffic."), t("- **Read signalling or content**\n- **Sit in the middle of a direct path** (both DTLS fingerprints are bound into its handshake)")],
    [t("A stolen phone or browser"), t("Until you remove it, a full browser or phone can:\n- **read all history** (its user key opens every content key in the keyring)\n- **control your devices that run AI**\n- **sign chain entries** such as adding a device of its own (which every device announces) or removing your other devices\nA limited one reads and controls only the devices that let it in."), t("After removal:\n- **sign entries**\n- **open channels**\n- **read anything sealed under the new keys**\n- **forge records with old stream keys**\n(against a Hub that withholds the removal, see [[2.6|t2-6]])")],
    [
      t("A stolen device that runs AI, or a program running as its user"),
      t("**Anything you can do on that device**, including reading its identity seed and acting as it, and **control the devices that run AI that let it in**, until it is removed or added again."),
      t("- **Read streams of devices that never let it control them**\n- **Sign chain entries or hold the user key** (it is never a full device)"),
    ],
    [
      t("A stolen password, passkey or mailbox"),
      t("- **Use the service and see the account and its devices**\n- **Register devices of its own**, which cannot join without a full device\n- With a passkey that may let devices join, **add one as a pending device**, which every device announces\n- With your mailbox, **sign in with a link**, which every full device announces (Hub)\n- With any of these and a browser of yours that signed out but still has its keys, **see your sessions at once**"),
      t("Without such a browser: **read or delete data**, or **take over a device**: a sign-in session sees only the account, its devices and the chain, and a device the chain does not list as active gets only ciphertext."),
    ],
    [
      t("Stolen recovery words, and your password, a passkey or your mailbox"),
      t("**Hold the keys to all history at once**. A device that joins with the words is pending: an honest Droppen Hub does not serve it the stored copies until it is approved or activates itself (Hub); a compromised Hub can serve them at once ([[3.4|t3-4]])."),
      t("**Control a device that runs AI or sign entries** for **24 hours** unless a full device approves; meanwhile every device warns, and any full device can veto."),
    ],
    [
      t("A modified web page"),
      t("Cloudflare builds my.droppen.app and www.droppen.app from GitHub main and hosts them; Droppen Hub serves older app paths on droppen.app. Served to you once, a modified page can do anything this browser can:\n- **read all history** (its user key opens every content key in the keyring)\n- **control your devices that run AI**\n- **sign chain entries** such as adding a device of its own (which every device announces, [[2.7|t2-7]])\n- since code on the same origin can unseal what the page stores, **export this browser's private keys and user keys**"),
      t("**Change the code of the local web app or the desktop app**, which load no code from Droppen Hub or Cloudflare."),
    ],
  ];
  return (
    <Section id="threats" seam="right" className={sectionScroll}>
        <Head
          label={sectionLabel(t, "threats")}
          title={t("Who could attack, and what each of them can do.")}
          lead={t("The design assumes Droppen Hub may be malicious, or compelled. Here is what each position can and cannot do, as the protocol stands today.")}
        />
        <Table label={t("Threat model")} heads={heads} rows={rows} />
        <Topic n="7.1" title={t("The web-delivery gap")}>
          <P>{t("Cloudflare builds **my.droppen.app** and **www.droppen.app** from this repository's main branch on GitHub and hosts them ([[docs/web-deploy.md]]). End-to-end encryption protects your data from Droppen Hub, but **not from a page changed at Cloudflare, GitHub or Droppen Hub, or by anyone with access to our accounts there, us included**: such a page can do anything this browser can. WebCrypto's non-extractable keys **do not stop code on the same origin**: such code can unseal the stored device key and user keys just as the real page does, and send them anywhere.")}</P>
          <P>{t("**www.droppen.app** shows this page and the other public ones: the same build as my.droppen.app, which never reads or stores a key there. Both are rebuilt from main on every change, so they can be newer than the latest release: to check them, build the same commit. **api.droppen.app** is the canonical address devices that run AI and relays connect to; droppen.app is the Hub's own address, still answers older installs, redirects public pages to www.droppen.app and serves an attested release on older app paths. A browser set up at droppen.app before the app moved to my.droppen.app either moves its keys to my.droppen.app once, from one page to the other inside the browser, or is added again as a new device; in both cases the keys never pass through the Hub.")}</P>
          <List
            items={[
              t("Each release carries **web-manifest.json**, the SHA-256 of every file of its web app, and since v0.2.127 a **signed attestation** of it, both made by the release workflow ([[.github/workflows/release.yml]]); the page's Content-Security-Policy allows only its own scripts. A script, [[scripts/verify-web.mjs]], compares what my.droppen.app, www.droppen.app and droppen.app serve with the latest release's manifest by default, and fails a page served without a sufficient Content-Security-Policy ([[docs/web-integrity.md]] says how)."),
              t("A check **cannot see a page served once, to one person**, nor clean a browser that already cached a bad one."),
              t("For high assurance, use the **desktop app**, signed with Apple's Developer ID and notarised on macOS (attested releases on Linux), or the **local web app** that the droppen program serves from its own binary: neither loads code from Droppen Hub or Cloudflare."),
            ]}
          />
          <P>{t("**Installing without trusting Droppen Hub**: droppen.app/install.sh comes from the Hub, and the release key it checks downloads with is written inside it. To take the Hub out of the install or upgrade, fetch the script and its Sigstore bundle from the GitHub release, verify them with gh attestation verify, and run that copy ([[Install without trusting Droppen Hub|docs/install.md#install-without-trusting-droppen-hub]]). This trusts GitHub, Sigstore and this repository's release workflow instead.")}</P>
        </Topic>
        <Topic n="7.2" title={t("Limits we know of")}>
          <List
            items={[
              t("**Metadata and traffic analysis**: padding hides a stored record's size within its bucket; it hides neither when you work nor, on a live channel, how much output there is or the rhythm of your typing."),
              t("**A Hub that withholds a removal** can keep a removed device in control for up to 7 days, and longer if it also freezes every other full device on the same head until one of them notices ([[section 2.6|t2-6]])."),
              t("On a device that runs AI, the **identity seed is a file** that any program running as its user can read. Keeping it in the system keychain comes later."),
              t("The pairing code's **Elligator 2 map is not constant-time**; the code is single-use and spent after one try."),
              t("**Notifications sent through Bark**, if you set it up, go to Bark's server unencrypted."),
              t("**Internal security reviews only**; no external audit yet."),
            ]}
          />
        </Topic>
    </Section>
  );
}
