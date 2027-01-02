/** Usage view parser. The CLI owns collection; the workbench only displays it. */

export interface UsageTokens {
  raw_input?: number;
  cached_input?: number;
  uncached_input?: number;
  output?: number;
}

export interface UsageSessionRow {
  harness: string;
  session: string;
  tokens?: UsageTokens;
  token_coverage?: string;
  turns: { human?: number; peer?: number; unknown?: number; model_calls?: number };
}

export interface UsageView {
  schema: string;
  coverage: { state: string; tokens: string; turns: string; coordination: string; notes?: string[] };
  tokens?: UsageTokens;
  turns: { human?: number; peer?: number; unknown?: number; model_calls?: number };
  coordination: {
    messages?: number;
    wake_requests?: number;
    native_acceptances?: number;
    presentations?: number;
  };
  price?: { currency_units: number; basis: string };
  sessions: UsageSessionRow[];
  page: { offset: number; limit: number; total: number };
  unavailable?: string;
  legacy?: boolean;
  loading?: boolean;
}

export function isUsageCommandUnavailable(error: unknown): boolean {
  return error instanceof Error && (error as Error & { code?: number }).code === 2 &&
    /unrecognized subcommand ['']usage['']/.test(error.message);
}

function optionalNumber(value: unknown): number | undefined {
  return typeof value === "number" && Number.isFinite(value) ? value : undefined;
}

function tokensOf(value: unknown): UsageTokens | undefined {
  if (!value || typeof value !== "object" || Array.isArray(value)) return undefined;
  const row = value as Record<string, unknown>;
  const tokens: UsageTokens = {
    raw_input: optionalNumber(row.raw_input),
    cached_input: optionalNumber(row.cached_input),
    uncached_input: optionalNumber(row.uncached_input),
    output: optionalNumber(row.output),
  };
  if (tokens.raw_input === undefined && tokens.cached_input === undefined &&
      tokens.uncached_input === undefined && tokens.output === undefined) {
    return undefined;
  }
  return tokens;
}

export function parseUsageReport(text: string): UsageView {
  const doc: unknown = JSON.parse(text);
  if (!doc || typeof doc !== "object" || Array.isArray(doc)) {
    throw new Error("usage report is not an object");
  }
  const value = doc as Record<string, unknown>;
  if (value.schema !== "stateroot.usage.v1") {
    throw new Error("unsupported usage schema");
  }
  const coverage = value.coverage;
  if (!coverage || typeof coverage !== "object" || Array.isArray(coverage)) {
    throw new Error("usage coverage missing");
  }
  const cov = coverage as Record<string, unknown>;
  if (typeof cov.state !== "string" || typeof cov.tokens !== "string") {
    throw new Error("usage coverage incomplete");
  }
  const sessions = Array.isArray(value.sessions) ? value.sessions.map((entry) => {
    if (!entry || typeof entry !== "object" || Array.isArray(entry)) {
      throw new Error("invalid usage session");
    }
    const row = entry as Record<string, unknown>;
    if (typeof row.harness !== "string" || typeof row.session !== "string") {
      throw new Error("usage session identity missing");
    }
    const turns = (row.turns && typeof row.turns === "object" && !Array.isArray(row.turns))
      ? row.turns as Record<string, unknown>
      : {};
    return {
      harness: row.harness,
      session: row.session,
      tokens: tokensOf(row.tokens),
      token_coverage: typeof row.token_coverage === "string" ? row.token_coverage : undefined,
      turns: {
        human: optionalNumber(turns.human),
        peer: optionalNumber(turns.peer),
        unknown: optionalNumber(turns.unknown),
        model_calls: optionalNumber(turns.model_calls),
      },
    };
  }) : [];
  const turns = (value.turns && typeof value.turns === "object" && !Array.isArray(value.turns))
    ? value.turns as Record<string, unknown>
    : {};
  const coordination = (value.coordination && typeof value.coordination === "object" && !Array.isArray(value.coordination))
    ? value.coordination as Record<string, unknown>
    : {};
  const page = (value.page && typeof value.page === "object" && !Array.isArray(value.page))
    ? value.page as Record<string, unknown>
    : {};
  const price = value.price && typeof value.price === "object" && !Array.isArray(value.price)
    ? value.price as Record<string, unknown>
    : undefined;
  return {
    schema: "stateroot.usage.v1",
    coverage: {
      state: cov.state,
      tokens: cov.tokens,
      turns: typeof cov.turns === "string" ? cov.turns : "unavailable",
      coordination: typeof cov.coordination === "string" ? cov.coordination : "unavailable",
      notes: Array.isArray(cov.notes) ? cov.notes.filter((n): n is string => typeof n === "string") : [],
    },
    tokens: tokensOf(value.tokens),
    turns: {
      human: optionalNumber(turns.human),
      peer: optionalNumber(turns.peer),
      unknown: optionalNumber(turns.unknown),
      model_calls: optionalNumber(turns.model_calls),
    },
    coordination: {
      messages: optionalNumber(coordination.messages),
      wake_requests: optionalNumber(coordination.wake_requests),
      native_acceptances: optionalNumber(coordination.native_acceptances),
      presentations: optionalNumber(coordination.presentations),
    },
    price: price && typeof price.currency_units === "number" && typeof price.basis === "string"
      ? { currency_units: price.currency_units, basis: price.basis }
      : undefined,
    sessions,
    page: {
      offset: typeof page.offset === "number" ? page.offset : 0,
      limit: typeof page.limit === "number" ? page.limit : sessions.length,
      total: typeof page.total === "number" ? page.total : sessions.length,
    },
  };
}

export function emptyUsage(partial?: Partial<UsageView>): UsageView {
  return {
    schema: "stateroot.usage.v1",
    coverage: { state: "unavailable", tokens: "unavailable", turns: "unavailable", coordination: "unavailable", notes: [] },
    turns: {},
    coordination: {},
    sessions: [],
    page: { offset: 0, limit: 50, total: 0 },
    ...partial,
  };
}
