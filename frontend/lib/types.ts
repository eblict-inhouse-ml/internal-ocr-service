// Response shapes of the backend's /api/web endpoints (camelCase).

export type JobStatus = "submitting" | "processing" | "queued" | "completed" | "failed";

export interface JobProgress {
  totalPages: number | null;
  processedPages: number | null;
  queuedPages: number | null;
  processingPages: number | null;
  estimatedTime: unknown;
}

export interface Job {
  id: string;
  status: JobStatus;
  filename: string;
  mediaType: string;
  pages: number;
  sizeBytes: number;
  progress: JobProgress | null;
  error: { code: string; message: string } | null;
  createdAt: string;
  updatedAt: string;
  finishedAt: string | null;
}

export interface JobPage {
  jobs: Job[];
  nextCursor: string | null;
}

export type Role = "admin" | "user";

export interface SessionInfo {
  user: { id: string; username: string; role: Role };
  csrfToken: string;
}

export interface PublicConfig {
  maxPages: number;
  maxUploadBytes: number;
  acceptedTypes: string[];
}

export interface UserRow {
  id: string;
  username: string;
  role: Role;
  isActive: boolean;
  createdAt: string;
  passwordChangedAt: string;
}

export interface ClientRow {
  id: string;
  clientId: string;
  name: string;
  isActive: boolean;
  ipAllowlist: string[];
  rateLimitPerMin: number;
  createdAt: string;
  revokedAt: string | null;
}

/** Create and rotate return the secret exactly once. */
export type IssuedClient = ClientRow & { secret: string };

export interface WebhookDelivery {
  eventId: string;
  status: string;
  attemptCount: number | null;
  lastResponseStatus: number | null;
  lastError: string | null;
}

export interface WebhookSnapshot {
  enabled: boolean;
  snapshot: { fetchedAt: string; deliveries: WebhookDelivery[]; error: string | null } | null;
}

export interface AuditEntry {
  id: number;
  at: string;
  actorKind: string;
  actorId: string | null;
  action: string;
  targetKind: string | null;
  targetId: string | null;
  sourceIp: string | null;
  outcome: string;
  details: Record<string, unknown>;
}

export interface AuditPage {
  entries: AuditEntry[];
  nextCursor: number | null;
}
