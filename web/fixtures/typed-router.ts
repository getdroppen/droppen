/**
 * OpenAPI-locked in-memory REST router for frontend preview and tests.
 *
 * Route paths, HTTP methods, path params, query params, JSON request bodies,
 * and JSON response payloads are all derived directly from the generated
 * `openapi-typescript` `paths` interface (`@/api/schema` or `@/api/hub-schema`).
 * Deleting a route, changing a method, renaming a param, or altering a response
 * schema in the backend OpenAPI spec fails `pnpm typecheck` at compile time.
 */

export type HttpMethod = "get" | "post" | "put" | "patch" | "delete";

/** Methods defined (not `never` / `undefined`) on `Paths[P]`. */
export type MethodsOf<Paths, P extends keyof Paths> = {
  [M in HttpMethod]: Paths[P] extends Record<M, infer Op>
    ? [Exclude<Op, undefined>] extends [never]
      ? never
      : M
    : never;
}[HttpMethod];

/** Paths in `Paths` that expose HTTP method `M`. */
export type PathsForMethod<Paths, M extends HttpMethod> = {
  [P in keyof Paths]: M extends MethodsOf<Paths, P> ? P : never;
}[keyof Paths];

type OperationOf<Paths, P extends keyof Paths, M extends HttpMethod> =
  Paths[P] extends Record<M, infer Op> ? Exclude<Op, undefined> : never;

type PathParamsOf<Op> = Op extends { parameters: { path: infer P } }
  ? [P] extends [never]
    ? Record<string, never>
    : P
  : Record<string, never>;

type QueryParamsOf<Op> = Op extends { parameters: { query?: infer Q } }
  ? [Exclude<Q, undefined>] extends [never]
    ? Record<string, never>
    : { [K in keyof Exclude<Q, undefined>]?: string }
  : Record<string, never>;

type JsonRequestBody<Op> = Op extends { requestBody: { content: { "application/json": infer B } } }
  ? B
  : Op extends { requestBody?: { content: { "application/json": infer B } } }
    ? B | undefined
    : undefined;

type StatusCodesOf<Op> = Op extends { responses: infer R } ? Extract<keyof R, number> : never;

type SuccessStatusOf<Op> = Op extends { responses: infer R }
  ? Extract<keyof R, 200 | 201 | 202 | 204>
  : never;

type ResponseBodyForStatus<Op, S extends number> = Op extends { responses: infer R }
  ? S extends keyof R
    ? R[S] extends { content: { "application/json": infer B } }
      ? B
      : R[S] extends { content?: never }
        ? undefined
        : Response
    : never
  : never;

type SuccessBodyOf<Op> = ResponseBodyForStatus<Op, SuccessStatusOf<Op>>;

const TYPED_REPLY = Symbol("typed-reply");

/** Structured JSON reply bound to one of the operation's documented status codes. */
export interface TypedReply {
  readonly [TYPED_REPLY]: true;
  readonly status: number;
  readonly body: unknown;
  readonly headers?: Record<string, string>;
}

function isTypedReply(value: unknown): value is TypedReply {
  return typeof value === "object" && value !== null && TYPED_REPLY in value;
}

export interface TypedRequestContext<Paths, P extends keyof Paths, M extends HttpMethod> {
  readonly params: PathParamsOf<OperationOf<Paths, P, M>>;
  readonly query: QueryParamsOf<OperationOf<Paths, P, M>>;
  readonly searchParams: URLSearchParams;
  readonly body: JsonRequestBody<OperationOf<Paths, P, M>>;
  readonly request: Request;
  readonly url: URL;
  /** Return an explicit status code documented by this OpenAPI operation. */
  reply<S extends StatusCodesOf<OperationOf<Paths, P, M>>>(
    status: S,
    body: ResponseBodyForStatus<OperationOf<Paths, P, M>, S>,
    headers?: Record<string, string>,
  ): TypedReply;
}

export type TypedRouteHandler<Paths, P extends keyof Paths, M extends HttpMethod> = (
  ctx: TypedRequestContext<Paths, P, M>,
) =>
  | SuccessBodyOf<OperationOf<Paths, P, M>>
  | TypedReply
  | Promise<SuccessBodyOf<OperationOf<Paths, P, M>> | TypedReply>;

export interface RawRequestContext<Paths, P extends keyof Paths, M extends HttpMethod> {
  readonly params: PathParamsOf<OperationOf<Paths, P, M>>;
  readonly query: QueryParamsOf<OperationOf<Paths, P, M>>;
  readonly searchParams: URLSearchParams;
  readonly request: Request;
  readonly url: URL;
}

export type RawRouteHandler<Paths, P extends keyof Paths, M extends HttpMethod> = (
  ctx: RawRequestContext<Paths, P, M>,
) => Response | Promise<Response>;

export type RequestInterceptor = (
  request: Request,
  url: URL,
) => Response | null | undefined | Promise<Response | null | undefined>;

interface Segment {
  readonly kind: "literal" | "param";
  readonly value: string;
}

interface CompiledRoute {
  readonly method: string;
  readonly pattern: string;
  readonly segments: readonly Segment[];
  readonly literalCount: number;
  readonly invoke: (request: Request, url: URL, rawParams: Record<string, string>) => Promise<Response>;
}

function compilePattern(pattern: string): { segments: Segment[]; literalCount: number } {
  const parts = pattern.split("/").filter(Boolean);
  let literalCount = 0;
  const segments: Segment[] = parts.map((part) => {
    if (part.startsWith("{") && part.endsWith("}") && part.length > 2) {
      return { kind: "param", value: part.slice(1, -1) };
    }
    literalCount += 1;
    return { kind: "literal", value: part };
  });
  return { segments, literalCount };
}

function matchSegments(segments: readonly Segment[], pathname: string): Record<string, string> | null {
  const parts = pathname.split("/").filter(Boolean);
  if (parts.length !== segments.length) return null;
  const params: Record<string, string> = {};
  for (let i = 0; i < segments.length; i += 1) {
    const seg = segments[i]!;
    const raw = parts[i]!;
    let decoded: string;
    try {
      decoded = decodeURIComponent(raw);
    } catch {
      return null;
    }
    if (seg.kind === "literal") {
      if (decoded !== seg.value) return null;
    } else {
      params[seg.value] = decoded;
    }
  }
  return params;
}

function jsonResponse(status: number, body: unknown, extraHeaders?: Record<string, string>): Response {
  const headers = new Headers(extraHeaders);
  if (status === 204 || body === undefined) {
    return new Response(null, { status, headers });
  }
  if (!headers.has("content-type")) headers.set("content-type", "application/json");
  return new Response(JSON.stringify(body), { status, headers });
}

export interface TypedRouter<Paths> {
  /** Register an OpenAPI-checked JSON route handler. */
  on<M extends HttpMethod, P extends PathsForMethod<Paths, M> & string>(
    method: M,
    path: P,
    handler: TypedRouteHandler<Paths, P, M>,
    options?: { successStatus?: SuccessStatusOf<OperationOf<Paths, P, M>> },
  ): TypedRouter<Paths>;
  /**
   * Register a raw `Response` handler for non-JSON responses (binary downloads,
   * SSE streams) while still locking HTTP method, path, params, and query
   * parameters to OpenAPI `Paths`.
   */
  onRaw<M extends HttpMethod, P extends PathsForMethod<Paths, M> & string>(
    method: M,
    pattern: P,
    handler: RawRouteHandler<Paths, P, M>,
  ): TypedRouter<Paths>;
  /** Optional hook run before route dispatch (e.g. error/latency injection). */
  setInterceptor(interceptor: RequestInterceptor | null): void;
  /** Dispatch a `Request` through registered routes. */
  handle(request: Request): Promise<Response>;
}

export interface TypedRouterNotFound {
  readonly method: string;
  readonly pathname: string;
  readonly request: Request;
  readonly url: URL;
}

export interface TypedRouterOptions {
  /** Called only when no registered route matches (never for deliberate 404s returned by a matched handler). */
  readonly onNotFound?: (info: TypedRouterNotFound) => void;
}

/**
 * Create an in-memory HTTP router whose routes are statically verified against
 * an `openapi-typescript` `paths` map.
 */
export function createTypedRouter<Paths>(options?: TypedRouterOptions): TypedRouter<Paths> {
  const routes: CompiledRoute[] = [];
  let interceptor: RequestInterceptor | null = null;

  function register(route: CompiledRoute): void {
    const existing = routes.findIndex((r) => r.method === route.method && r.pattern === route.pattern);
    if (existing >= 0) routes[existing] = route;
    else routes.push(route);
    // Static segments win over `{param}` segments regardless of registration order.
    routes.sort((a, b) => {
      if (a.segments.length !== b.segments.length) return a.segments.length - b.segments.length;
      if (a.literalCount !== b.literalCount) return b.literalCount - a.literalCount;
      for (let i = 0; i < a.segments.length; i += 1) {
        const aLit = a.segments[i]!.kind === "literal" ? 1 : 0;
        const bLit = b.segments[i]!.kind === "literal" ? 1 : 0;
        if (aLit !== bLit) return bLit - aLit;
      }
      return a.pattern.localeCompare(b.pattern);
    });
  }

  const router: TypedRouter<Paths> = {
    on(method, path, handler, options) {
      const upper = method.toUpperCase();
      const { segments, literalCount } = compilePattern(path);
      const defaultStatus = options?.successStatus ?? 200;
      register({
        method: upper,
        pattern: path,
        segments,
        literalCount,
        async invoke(request, url, rawParams) {
          const hasBody = upper !== "GET" && upper !== "HEAD";
          const contentType = (request.headers.get("content-type") ?? "").toLowerCase();
          const shouldParseJson = contentType === "" || contentType.includes("application/json");
          let parsedBody: ReturnType<Request["json"]> extends Promise<infer B> ? B : never = undefined;
          if (hasBody && shouldParseJson) {
            const text = await request.text();
            if (text.length > 0) {
              try {
                parsedBody = JSON.parse(text);
              } catch {
                return jsonResponse(400, { error: "invalid_json" });
              }
            }
          }
          const queryObj = Object.assign(Object.create(null), Object.fromEntries(url.searchParams.entries()));
          const paramsObj = Object.assign(Object.create(null), rawParams);
          const result = await handler({
            params: paramsObj,
            query: queryObj,
            searchParams: url.searchParams,
            body: parsedBody,
            request,
            url,
            reply(status, body, headers) {
              return { [TYPED_REPLY]: true, status, body, headers };
            },
          });
          if (result instanceof Response) return result;
          if (isTypedReply(result)) {
            if (result.body instanceof Response) return result.body;
            return jsonResponse(result.status, result.body, result.headers);
          }
          return jsonResponse(defaultStatus, result);
        },
      });
      return router;
    },

    onRaw(method, pattern, handler) {
      const upper = method.toUpperCase();
      const { segments, literalCount } = compilePattern(pattern);
      register({
        method: upper,
        pattern,
        segments,
        literalCount,
        async invoke(request, url, rawParams) {
          const queryObj = Object.assign(Object.create(null), Object.fromEntries(url.searchParams.entries()));
          const paramsObj = Object.assign(Object.create(null), rawParams);
          return handler({
            params: paramsObj,
            query: queryObj,
            searchParams: url.searchParams,
            request,
            url,
          });
        },
      });
      return router;
    },

    setInterceptor(next) {
      interceptor = next;
    },

    async handle(request) {
      const url = new URL(request.url, "http://preview.invalid");
      if (interceptor) {
        const intercepted = await interceptor(request, url);
        if (intercepted) return intercepted;
      }
      const method = request.method.toUpperCase();
      for (const route of routes) {
        if (route.method !== method) continue;
        const params = matchSegments(route.segments, url.pathname);
        if (params !== null) {
          return route.invoke(request, url, params);
        }
      }
      options?.onNotFound?.({ method, pathname: url.pathname, request, url });
      return jsonResponse(404, {
        error: "mock_not_found",
        message: `No mock route registered for ${method} ${url.pathname}`,
      });
    },
  };

  return router;
}
