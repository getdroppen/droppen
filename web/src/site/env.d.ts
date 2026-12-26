import type { HubHosts } from "@/lib/hub/hosts";

declare global {
  interface ImportMetaEnv {
    /** Only in the site build (`web/build/site-build.ts`): the hub's hosts, as `/.well-known/droppen-hub` names them. */
    readonly SITE_HOSTS: HubHosts;
    /** Only in the site build: what a link to the site shows (`web/index.html`). */
    readonly SITE_CARD: { title: string; description: string };
  }
}
