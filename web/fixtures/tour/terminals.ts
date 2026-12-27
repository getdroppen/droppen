/** What the product tour's two terminals have printed. */
import type { Clock } from "../datasets/common";
import { npmHeader, TOUR_CODE } from "./content";

export const TOUR_SHELL = "tour-term-shop-api";
export const TOUR_DEV_SERVER = "tour-term-web";

const paint = (code: string) => (text: string) => `\x1b[${code}m${text}\x1b[0m`;
const [bold, dim, green, blue, magenta, cyan, yellow, white] = ["1", "2", "32", "34", "35", "36", "33", "37"].map(paint) as [
  (t: string) => string,
  (t: string) => string,
  (t: string) => string,
  (t: string) => string,
  (t: string) => string,
  (t: string) => string,
  (t: string) => string,
  (t: string) => string,
];

const prompt = (dir: string, branch: string) => `${bold(green("dev@macbook"))} ${bold(blue(`~/code/${dir}`))} ${magenta(`(${branch})`)} $ `;

const suite = (name: string, tests: readonly (readonly [string, string])[], total: string) => [
  `▶ ${white(name)}`,
  ...tests.map(([test, ms]) => `  ${green(`✔ ${test}`)} ${dim(`(${ms}ms)`)}`),
  `${green(`✔ ${name}`)} ${dim(`(${total}ms)`)}`,
];

const shell = () => {
  const at = prompt("shop-api", "feat/orders-rate-limit");
  const log = (hash: string, text: string, refs = "") => `* ${yellow(hash)} ${refs}${text}`;
  return [
    `${at}git log --oneline --graph --decorate -7`,
    log("6fc306e", "feat(orders): rate limit POST /orders per API key", `${yellow("(")}${bold(cyan("HEAD -> "))}${bold(green("feat/orders-rate-limit"))}${yellow(")")} `),
    log("08949d5", "fix(orders): an empty status filter means no filter", `${yellow("(")}${bold(green("main"))}${yellow(")")} `),
    log("8259f6f", "perf(orders): index account_id, created_at"),
    log("5f7e51f", "test(orders): cover status filters"),
    log("b1ac7e3", "feat(orders): cursor pagination"),
    log("104e112", "feat(orders): create and list orders"),
    log("d35a08c", "chore: initial express app"),
    `${at}npm test`,
    "",
    ...npmHeader("shop-api", "1.4.0", "test", "node --test"),
    ...suite("rateLimit", [["counts per API key, not per IP", "1.31"], ["resets when the window ends", "1.02"], ["sets Retry-After on a 429", "0.64"], ["fails open when Redis is down", "0.83"]], "4.42"),
    ...suite(
      "POST /orders",
      [["creates an order", "3.02"], ["rejects a missing API key", "0.51"], ["rejects an empty cart", "0.48"], ["rejects an unknown product", "0.62"], ["keeps the idempotency key", "1.76"], ["answers 429 once a key is over its limit", "4.21"]],
      "11.3",
    ),
    ...suite("GET /orders", [["lists the caller's orders", "1.94"], ["paginates with a cursor", "1.22"], ["filters by status", "0.97"], ["never shows another account's orders", "1.15"]], "6.08"),
    ...["tests 14", "suites 3", "pass 14", "fail 0", "duration_ms 351.7"].map((line) => blue(`ℹ ${line}`)),
    at,
  ].join("\r\n");
};

/** `npm run dev`, and the updates the agent's edits to the checkout page cause. */
const devServer = (clock: Clock) => {
  const at = (minutes: number) => dim(new Date(clock.now - minutes * 60_000).toLocaleTimeString("en-US", { hour: "numeric", minute: "2-digit", second: "2-digit" }));
  const update = (minutes: number, file: string) => `${at(minutes)} ${bold(cyan("[vite]"))} ${yellow("(client)")} ${green("hmr update")} ${dim(file)}`;
  return [
    `${prompt("web", "feat/checkout-dark-mode")}npm run dev`,
    "",
    ...npmHeader("web", "0.9.0", "dev", "vite"),
    `  ${bold(green("VITE"))} ${green("v7.1.4")}  ${dim("ready in")} ${bold("412")} ${dim("ms")}`,
    "",
    `  ${green("➜")}  ${bold("Local")}:   ${cyan(`http://localhost:${bold("5173")}/`)}`,
    `  ${dim(green("➜"))}  ${dim("Network: use --host to expose")}`,
    `  ${dim(green("➜"))}  ${dim("press h + enter to show help")}`,
    update(4.1, "/src/checkout/Summary.tsx"),
    update(3.8, "/src/checkout/PaymentForm.tsx"),
    update(3.1, "/src/checkout/AddressCard.tsx"),
    "",
  ].join("\r\n");
};

/** The two terminals' ids, titles and what each replays when it is opened. */
export function tourTerminals(clock: Clock) {
  return {
    terminals: [
      { id: TOUR_SHELL, title: "shop-api", cwd: `${TOUR_CODE}/shop-api`, createdAt: clock.minutesAgo(48) },
      { id: TOUR_DEV_SERVER, title: "web", cwd: `${TOUR_CODE}/web`, createdAt: clock.minutesAgo(12) },
    ],
    replays: { [TOUR_SHELL]: shell(), [TOUR_DEV_SERVER]: devServer(clock) },
  };
}
