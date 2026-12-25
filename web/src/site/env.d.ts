import type { HubHosts } from "@/lib/hub/hosts";

declare global {
  interface ImportMetaEnv {
    /** Only in the site build (`web/build/site-build.ts`): the hub's hosts, as `/.well-known/droppen-hub` names them. */
    readonly SITE_HOSTS: HubHosts;
  }
}
