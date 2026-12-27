/**
 * The sessions on the product tour's three computers. The story: Claude Code
 * added rate limiting to an orders API on the MacBook and asks one thing before
 * it goes on; around it, sessions that work, that finished, and that are read.
 */
import type { Clock } from "../datasets/common";
import {
  createResident,
  createSessionRecord,
  createSessionSummary,
  createTranscriptItem,
  type SessionQuestion,
  type SessionRecord,
  type Source,
} from "../datasets/sessions";
import { CLAUDE_MODEL, CODEX_MODEL, npmHeader, say, TOUR_CODE, TOUR_HOME, transcript, type TranscriptBuilder } from "./content";

export const TOUR_ASK = "tour-rate-limit";
export const TOUR_WORK = "tour-dark-mode";
export const TOUR_DEPLOY = "tour-health-check";

const SHOP = `${TOUR_CODE}/shop-api`;
const WEB = `${TOUR_CODE}/web`;
const INFRA = `${TOUR_CODE}/infra`;
const DOCS = `${TOUR_CODE}/docs`;

interface Spec {
  readonly id: string;
  readonly source: Extract<Source, "claude" | "codex">;
  readonly title: string;
  readonly cwd: string;
  readonly branch?: string;
  /** Minutes since it last changed. */
  readonly updated: number;
  /** Minutes since the turn in flight started. */
  readonly working?: number;
  readonly asking?: SessionQuestion;
  readonly unread?: number;
  readonly contextTokens?: number;
  build(t: TranscriptBuilder): void;
}

function session(clock: Clock, spec: Spec): SessionRecord {
  const model = spec.source === "codex" ? CODEX_MODEL : CLAUDE_MODEL;
  const built = transcript(clock, spec.id, model);
  spec.build(built);
  const busy = spec.working !== undefined;
  const summary = createSessionSummary(
    {
      id: spec.id,
      source: spec.source,
      title: spec.title,
      cwd: spec.cwd,
      filePath: `${TOUR_HOME}/.droppen/sessions/${spec.source}/${spec.id}.jsonl`,
      gitBranch: spec.branch ?? "main",
      activity: busy ? "working" : "idle",
      status: busy ? "running" : "idle",
      asking: spec.asking !== undefined,
      attentionAt: spec.asking || spec.unread ? clock.minutesAgo(spec.updated) : null,
      unread: Boolean(spec.unread),
      unreadCount: spec.unread ?? 0,
      resident: createResident({
        phase: busy ? "working" : "idle",
        asking: spec.asking !== undefined,
        turnStartedAt: spec.working === undefined ? null : clock.minutesAgo(spec.working),
      }),
      createdAt: clock.minutesAgo(spec.updated + 90),
      updatedAt: clock.minutesAgo(spec.updated),
    },
    clock,
  );
  const effort = "medium";
  return createSessionRecord(summary, built.items, {
    cliChoice: {
      model: spec.source === "codex" ? CODEX_MODEL : "opus",
      effort,
      permission: spec.source === "codex" ? "auto" : "acceptEdits",
      at: summary.updatedAt,
    },
    peek: { model, effort },
    contextTokens: spec.contextTokens ?? 42_000,
    contextWindow: spec.source === "codex" ? 400_000 : 1_000_000,
    questions: spec.asking ? [spec.asking] : [],
    claudeRoot: spec.source === "claude" ? "local" : null,
    injection: spec.working === undefined ? null : { state: "running", startedAt: clock.minutesAgo(spec.working), finishedAt: null, error: null, interrupted: false },
  });
}

const TESTS_PASS = `${npmHeader("shop-api", "1.4.0", "test", "node --test test/orders test/middleware").join("\n")}
▶ POST /orders
  ✔ creates an order (3.0ms)
  ✔ rejects a missing API key (0.5ms)
  ✔ answers 429 once a key is over its limit (4.2ms)
▶ rateLimit
  ✔ counts per API key, not per IP (1.3ms)
  ✔ resets when the window ends (1.0ms)
  ✔ sets Retry-After on a 429 (0.6ms)
  ✔ fails open when Redis is down (0.8ms)
ℹ tests 19
ℹ pass 19
ℹ fail 0`;

const RATE_LIMIT_TS = `import type { RequestHandler } from "express";
import { redis } from "../lib/redis";

/** A fixed window per key, counted in Redis so every instance shares it. */
export function rateLimit({ key, limit, windowSec = 60 }: Options): RequestHandler {
  return async (req, res, next) => {
    const window = Math.floor(Date.now() / 1000 / windowSec);
    const used = await redis.incr(\`rl:\${key(req)}:\${window}\`);
    if (used > limit) return res.status(429).json({ error: "rate_limited" });
    next();
  };
}`;

/** Claude Code adds the limiter, then asks how high the limit should be. */
function askSession(clock: Clock): SessionRecord {
  const question: SessionQuestion = {
    requestId: "req-tour-limit",
    toolUseId: "tu-tour-limit",
    state: "pending",
    createdAt: clock.minutesAgo(1),
    answeredAt: null,
    answeredBy: null,
    answers: null,
    response: null,
    questions: [
      {
        header: say("Limit", "限额"),
        question: say("How many POST /orders requests per API key should be allowed?", "每个 API key 允许多少次 POST /orders 请求？"),
        multiSelect: false,
        options: [
          { label: say("60 per minute", "每分钟 60 次"), description: say("Recommended: about 3× the busiest client's peak today", "推荐：约为目前最忙的客户端峰值的 3 倍") },
          { label: say("20 per minute", "每分钟 20 次"), description: say("Strict; the nightly import would need its own key", "较严格；夜间批量导入需要单独的 key") },
          { label: say("300 per minute", "每分钟 300 次"), description: say("Only stops runaway retry loops", "只拦截失控的重试循环") },
        ],
      },
    ],
  };
  const record = session(clock, {
    id: TOUR_ASK,
    source: "claude",
    title: say("Rate-limit the orders API", "给订单接口加限流"),
    cwd: SHOP,
    branch: "feat/orders-rate-limit",
    updated: 1,
    working: 6,
    asking: question,
    contextTokens: 61_000,
    build(t) {
      t.user(6, say("Add rate limiting to POST /orders, one integration keeps hammering it. Per API key, please.", "给 POST /orders 加个限流，有个对接方一直在频繁请求。按 API key 限。"));
      t.agent(6, say("I'll check how the middleware and Redis are wired first.", "我先看看中间件和 Redis 是怎么接的。"));
      t.tool(5, { name: "Grep", text: "createClient|redis\\.", result: 'src/lib/redis.ts:4:export const redis = createClient({ url: config.redisUrl });' });
      t.tool(5, { name: "Read", text: `${SHOP}/src/app.ts`, result: '     1→import express from "express";\n     2→import { redis } from "./lib/redis";' });
      t.agent(
        4,
        say(
          "Redis is already shared by every API instance, so a fixed-window counter there limits each key across the whole fleet. Adding the middleware:",
          "所有 API 实例共用一个 Redis，在里面做固定窗口计数，就能按 key 跨实例限流。先加中间件：",
        ),
      );
      t.tool(4, { name: "Write", text: `${SHOP}/src/middleware/rate-limit.ts`, detail: RATE_LIMIT_TS, result: `File created successfully at: ${SHOP}/src/middleware/rate-limit.ts` });
      t.tool(3, {
        name: "Edit",
        text: `${SHOP}/src/routes/orders.ts`,
        result: `The file ${SHOP}/src/routes/orders.ts has been updated.`,
        patch: {
          start: 14,
          lines: [
            ' router.get("/:id", requireApiKey, getOrder);',
            '-router.post("/", requireApiKey, createOrder);',
            "+const limitOrders = rateLimit({ key: (req) => req.apiKey.id, limit: config.orderLimit });",
            '+router.post("/", requireApiKey, limitOrders, createOrder);',
            ' router.delete("/:id", requireApiKey, cancelOrder);',
          ],
        },
      });
      t.tool(3, {
        name: "Bash",
        text: say("Run the orders and middleware tests", "运行订单和中间件测试"),
        meta: "$ npm test -- test/orders test/middleware",
        detail: "npm test -- test/orders test/middleware",
        result: TESTS_PASS,
      });
      t.agent(1, say("The limiter is in and all 19 tests pass. One decision before I set the production default:", "限流已经接上，19 个测试全部通过。设置生产环境默认值之前，需要你定一下："));
    },
  });
  record.items.push(
    createTranscriptItem({
      role: "assistant",
      kind: "tool_use",
      toolName: "AskUserQuestion",
      toolUseId: "tu-tour-limit",
      model: CLAUDE_MODEL,
      text: question.questions[0]!.question,
      question: question.questions,
      timestamp: clock.minutesAgo(1),
    }),
  );
  return record;
}

/** Claude Code at work: three edits, a green test run, a screenshot run in flight. */
function workSession(clock: Clock): SessionRecord {
  const dir = `${WEB}/src/checkout`;
  return session(clock, {
    id: TOUR_WORK,
    source: "claude",
    title: say("Dark mode for checkout", "结算页适配深色模式"),
    cwd: WEB,
    branch: "feat/checkout-dark-mode",
    updated: 1,
    working: 6,
    contextTokens: 48_000,
    build(t) {
      t.user(
        6,
        say(
          "The checkout page ignores dark mode. Move its hard-coded colours to the theme tokens and check the contrast in both themes.",
          "结算页不跟随深色模式。把里面写死的颜色换成主题 token，两种主题下都检查一下对比度。",
        ),
      );
      t.agent(6, say("Finding the hard-coded colours first.", "先把写死的颜色找出来。"));
      t.tool(5, { name: "Grep", text: "bg-white|text-gray-\\d+|#[0-9a-f]{6}", result: "src/checkout/Summary.tsx:6\nsrc/checkout/PaymentForm.tsx:5\nsrc/checkout/AddressCard.tsx:3" });
      t.tool(4, {
        name: "Edit",
        text: `${dir}/Summary.tsx`,
        result: `The file ${dir}/Summary.tsx has been updated.`,
        patch: {
          start: 2,
          lines: ["   return (", '-    <section className="bg-white text-gray-900">', '+    <section className="bg-surface text-fg">', "       <h2>Order summary</h2>"],
        },
      });
      t.tool(4, {
        name: "Edit",
        text: `${dir}/PaymentForm.tsx`,
        result: `The file ${dir}/PaymentForm.tsx has been updated.`,
        patch: {
          start: 31,
          lines: ["       <input", '-        className="border-gray-200 bg-white"', '+        className="border-border bg-surface"', '         name="card"'],
        },
      });
      t.tool(3, {
        name: "Edit",
        text: `${dir}/AddressCard.tsx`,
        result: `The file ${dir}/AddressCard.tsx has been updated.`,
        patch: { start: 12, lines: ['-    <p style={{ color: "#6b7280" }}>{line2}</p>', '+    <p className="text-muted">{line2}</p>'] },
      });
      t.tool(2, {
        name: "Bash",
        text: say("Run the checkout tests", "运行结算页测试"),
        meta: "$ npm test -- src/checkout",
        detail: "npm test -- src/checkout",
        result:
          `${npmHeader("web", "0.9.0", "test", "vitest run src/checkout").join("\n")}\n ✓ src/checkout/Summary.test.tsx (5 tests) 41ms\n ✓ src/checkout/PaymentForm.test.tsx (8 tests) 63ms\n ✓ src/checkout/AddressCard.test.tsx (3 tests) 17ms\n\n Test Files  3 passed (3)\n      Tests  16 passed (16)\n   Duration  1.14s`,
      });
      t.agent(1.2, say("Every colour is on a token now. Taking screenshots in both themes to check the contrast:", "颜色都换成 token 了。接下来在两种主题下截图，检查对比度："));
      t.tool(1, {
        name: "Bash",
        text: say("Screenshot checkout in both themes", "在两种主题下截图结算页"),
        meta: "$ npx playwright test checkout --project=light --project=dark",
        detail: "npx playwright test checkout --project=light --project=dark",
        result: null,
      });
    },
  });
}

/** Codex, done: the deploy script waits for a health check and rolls back. */
function deploySession(clock: Clock): SessionRecord {
  return session(clock, {
    id: TOUR_DEPLOY,
    source: "codex",
    title: say("Add a health check to the deploy script", "给部署脚本加健康检查"),
    cwd: INFRA,
    updated: 180,
    build(t) {
      t.user(
        184,
        say(
          "deploy.sh reports success even when the new version never comes up. Make it wait for /health and roll back if it doesn't pass.",
          "deploy.sh 在新版本没起来的时候也报成功。让它等 /health 通过，不通过就回滚。",
        ),
      );
      t.tool(183, { name: "shell", text: "$ sed -n '20,40p' scripts/deploy.sh", result: 'kubectl set image deploy/api api="$IMAGE"\nkubectl rollout status deploy/api --timeout=120s' });
      t.tool(182, {
        name: "apply_patch",
        text: "scripts/deploy.sh",
        detail:
          '*** Update File: scripts/deploy.sh\n@@\n kubectl set image deploy/api api="$IMAGE"\n-kubectl rollout status deploy/api --timeout=120s\n+if ! wait_healthy "$API_URL/health" 60; then\n+  kubectl rollout undo deploy/api\n+  exit 1\n+fi',
        result: "Success. Updated the following files:\nM scripts/deploy.sh",
      });
      t.tool(181, { name: "shell", text: "$ shellcheck scripts/deploy.sh", result: "ok" });
      t.agent(
        180,
        say(
          "deploy.sh now waits up to 60 s for `/health` after the rollout and runs `kubectl rollout undo` if it never passes, exiting non-zero so CI marks the deploy as failed.",
          "deploy.sh 现在会在发布后最多等 60 秒检查 `/health`，一直不通过就执行 `kubectl rollout undo` 回滚，并以非零状态退出，CI 会把这次部署标记为失败。",
        ),
      );
    },
  });
}

/** A finished session: one prompt, one answer. */
function done(clock: Clock, spec: Omit<Spec, "build"> & { readonly prompt: string; readonly answer: string }): SessionRecord {
  return session(clock, {
    ...spec,
    build(t) {
      t.user(spec.updated + 12, spec.prompt);
      t.agent(spec.updated, spec.answer);
    },
  });
}

const HOUR = 60;
const DAY = 24 * HOUR;

/** On the MacBook, the computer the app's window is on. */
export function macbookSessions(clock: Clock): SessionRecord[] {
  return [
    askSession(clock),
    workSession(clock),
    session(clock, {
      id: "tour-csv-export",
      source: "codex",
      title: say("CSV export for orders", "订单支持导出 CSV"),
      cwd: WEB,
      updated: 4,
      working: 14,
      build(t) {
        t.user(14, say("Add a CSV export button to the admin orders page. Stream it, some accounts have a million rows.", "管理后台的订单页加一个导出 CSV 的按钮。要流式导出，有的账户有上百万行。"));
        t.agent(4, say("The export streams now. Writing a test with a million rows to check the memory stays flat.", "已经改成流式导出。正在写一个一百万行的测试，确认内存不会涨上去。"));
      },
    }),
    done(clock, {
      id: "tour-orders-docs",
      source: "codex",
      title: say("Document the orders endpoints", "补全订单接口文档"),
      cwd: DOCS,
      updated: 24,
      unread: 1,
      prompt: say("The API reference has nothing on the orders endpoints yet. Write it from the shop-api routes.", "API 参考文档里还没有订单接口。照着 shop-api 的路由写一份。"),
      answer: say("Added `api/orders.md`: both endpoints, their parameters and errors, with a curl example each.", "已新增 `api/orders.md`：两个接口的参数和错误码都写了，各配一个 curl 示例。"),
    }),
    done(clock, {
      id: "tour-flaky-e2e",
      source: "claude",
      title: say("Fix the flaky checkout e2e test", "修复结算流程不稳定的 e2e 测试"),
      cwd: WEB,
      updated: 2 * HOUR,
      prompt: say("checkout.spec.ts fails about one run in five on CI. Fix it properly, no retries.", "checkout.spec.ts 在 CI 上大概五次失败一次。查清原因再修，别靠重试。"),
      answer: say("Fixed. The test now waits for the updated total before paying. 20 runs in a row pass.", "修好了。测试现在会等新的总价出来再点支付，连跑 20 次全部通过。"),
    }),
    deploySession(clock),
    done(clock, {
      id: "tour-orders-query",
      source: "claude",
      title: say("Speed up the orders list query", "优化订单列表查询"),
      cwd: SHOP,
      updated: DAY + 2 * HOUR,
      prompt: say("GET /orders takes over a second for big accounts. Can you make it fast?", "大客户调 GET /orders 要一秒多，能优化一下吗？"),
      answer: say("Added an index on `(account_id, created_at DESC)`. The same query now takes 0.4 ms instead of 1.18 s.", "加了 `(account_id, created_at DESC)` 索引，同一个查询从 1.18 秒降到 0.4 毫秒。"),
    }),
  ];
}

/** On the Linux server, with no screen. */
export function serverSessions(clock: Clock): SessionRecord[] {
  return [
    done(clock, {
      id: "tour-postgres",
      source: "claude",
      title: say("Upgrade staging to Postgres 16", "把 staging 升级到 Postgres 16"),
      cwd: INFRA,
      branch: "staging-pg16",
      updated: 11,
      unread: 1,
      prompt: say("Bump staging's Postgres from 14 to 16. Plan first, then apply.", "把 staging 的 Postgres 从 14 升到 16。先 plan，再 apply。"),
      answer: say("Staging is on Postgres 16.4, and its smoke tests pass.", "staging 已经升级到 Postgres 16.4，冒烟测试全部通过。"),
    }),
    session(clock, {
      id: "tour-load-test",
      source: "codex",
      title: say("Load-test staging", "对 staging 做压力测试"),
      cwd: SHOP,
      updated: 2,
      working: 9,
      build(t) {
        t.user(9, say("Run the load test against staging and tell me where it starts to slow down.", "对 staging 跑一遍压力测试，告诉我从多少并发开始变慢。"));
        t.agent(2, say("At 400 requests per second p95 is still 38 ms. Stepping up to 800 now.", "每秒 400 次请求时，p95 还是 38 毫秒。现在升到 800。"));
      },
    }),
    done(clock, {
      id: "tour-backups",
      source: "claude",
      title: say("Check last night's backup", "检查昨晚的备份"),
      cwd: INFRA,
      updated: 38,
      unread: 1,
      prompt: say("Restore last night's backup into a scratch database and check it.", "把昨晚的备份恢复到一个临时数据库里，检查一下。"),
      answer: say("The restore took 4 minutes, and the row counts match. The scratch database is gone again.", "恢复用了 4 分钟，每张表的行数都对得上。临时数据库已经删掉。"),
    }),
    done(clock, {
      id: "tour-ci-node",
      source: "claude",
      title: say("Move CI to Node 22", "CI 升级到 Node 22"),
      cwd: INFRA,
      updated: 4 * HOUR,
      prompt: say("Our CI still runs Node 18. Move every workflow to Node 22.", "CI 还在用 Node 18。把所有 workflow 都升到 Node 22。"),
      answer: say("All three workflows now use Node 22, and the full CI run is green.", "三个 workflow 都换成了 Node 22，完整跑了一遍 CI，全部通过。"),
    }),
  ];
}

/** On the Mac mini, which is offline: read from its copy. */
export function miniSessions(clock: Clock): SessionRecord[] {
  return [
    done(clock, {
      id: "tour-images",
      source: "claude",
      title: say("Compress the product images", "压缩商品图片"),
      cwd: WEB,
      updated: DAY + 3 * HOUR,
      prompt: say("The product images are too heavy. Convert them to WebP.", "商品图片太大了，都转成 WebP。"),
      answer: say("Converted 182 images; the category page went from 6.4 MB to 1.9 MB.", "转换了 182 张图片，分类页从 6.4 MB 降到 1.9 MB。"),
    }),
  ];
}
