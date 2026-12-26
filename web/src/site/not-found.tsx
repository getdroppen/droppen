import { BrandMark } from "@/components/brand-mark";
import { ButtonLink, DocumentHead } from "@/features/landing/page-kit";
import { APP_PATH, publicHref } from "@/features/landing/route";

export const NOT_FOUND = {
  title: "Page not found — Droppen",
  description: "There is no page at this address.",
};

/**
 * What a site host answers, with a real 404, for an address that is no page.
 * Plain HTML in English, with no script to take it over: only links.
 */
export function NotFoundPage() {
  return (
    <div data-testid="not-found" className="h-full w-full overflow-x-hidden overflow-y-auto bg-bg text-base">
      <header className="sticky top-0 z-40 h-14 shrink-0 border-b border-border bg-bg md:px-8">
        <div className="relative mx-auto flex h-full max-w-[1360px] items-center gap-3 px-6 max-md:px-4 md:border-x md:border-border">
          <a href="/" className="flex items-center gap-3" aria-label="Droppen">
            <BrandMark size={20} />
            <span className="font-mono text-base font-medium text-fg">Droppen</span>
          </a>
        </div>
      </header>
      <div className="md:px-8">
        <main className="mx-auto max-w-[1360px] md:border-x md:border-border" style={{ minHeight: "calc(100svh - 3.5rem)" }}>
          <DocumentHead center label="404" title="Page not found" lead="There is no page at this address. The link may be old, or mistyped." />
          <div className="flex flex-wrap items-center justify-center gap-3 px-6 max-md:px-4">
            <ButtonLink variant="primary" href="/">
              Go to the home page
            </ButtonLink>
            <ButtonLink href={publicHref(APP_PATH)}>Open app</ButtonLink>
          </div>
        </main>
      </div>
    </div>
  );
}
