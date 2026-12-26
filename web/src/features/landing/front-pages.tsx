import { lazyView } from "@/components/lazy-boundary";
import { SIGNUP_CONFIG } from "@/lib/hub/api-views";
import type { WaitlistApi } from "@/lib/hub/waitlist";
import type { FrontPage } from "./route";
import { pageViews } from "./site-hooks";

const FRONT_FALLBACK = <div className="h-full w-full bg-bg" />;

const LandingPage = lazyView(
  () => Promise.all([import("@/features/landing/landing"), import("react-isokit/styles.css")]).then(([mod]) => mod),
  "default",
  { fallback: FRONT_FALLBACK },
);
const DownloadPage = lazyView(() => import("@/features/landing/download"), "default", { fallback: FRONT_FALLBACK });
const PricingPage = lazyView(() => import("@/features/landing/pricing"), "default", { fallback: FRONT_FALLBACK });
const PrivacyPage = lazyView(() => import("@/features/landing/privacy"), "default", { fallback: FRONT_FALLBACK });
const SecurityPage = lazyView(() => import("@/features/landing/security/security"), "default", { fallback: FRONT_FALLBACK });
const TermsPage = lazyView(() => import("@/features/landing/terms/terms"), "default", { fallback: FRONT_FALLBACK });

if (import.meta.env?.MODE === "site") {
  Object.assign(pageViews, {
    landing: LandingPage,
    download: DownloadPage,
    pricing: PricingPage,
    privacy: PrivacyPage,
    security: SecurityPage,
    terms: TermsPage,
  } satisfies typeof pageViews);
}

export function FrontPageView({ page, signedIn, api }: { page: FrontPage; signedIn: boolean; api: WaitlistApi }) {
  return page === "download" ? (
    <DownloadPage signedIn={signedIn} />
  ) : page === "pricing" ? (
    <PricingPage signedIn={signedIn} api={api} signup={SIGNUP_CONFIG.signup} />
  ) : page === "privacy" ? (
    <PrivacyPage signedIn={signedIn} />
  ) : page === "security" ? (
    <SecurityPage signedIn={signedIn} />
  ) : page === "terms" ? (
    <TermsPage signedIn={signedIn} />
  ) : (
    <LandingPage signedIn={signedIn} signup={SIGNUP_CONFIG.signup} />
  );
}
