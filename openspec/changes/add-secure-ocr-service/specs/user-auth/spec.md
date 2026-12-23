# Spec Delta

## Purpose

Defines how people sign in to and use the web UI: local accounts, password handling, sessions, CSRF protection, roles, and admin user management, including bootstrapping the first administrator.

## ADDED Requirements

### Requirement: Web API surface
The service SHALL expose a web API under `/api/web` for the frontend. Except for login and public configuration, every endpoint SHALL require a valid user session. Machine-client signatures SHALL NOT be accepted on these endpoints.

#### Scenario: Unauthenticated access
- **WHEN** a request to `/api/web/jobs` has no valid session
- **THEN** the response is HTTP 401 with error code `UNAUTHORIZED`

### Requirement: Local accounts with strong password storage
User accounts SHALL be stored locally with a unique username, a role (`admin` or `user`), and an active flag. Passwords SHALL be hashed with Argon2id using per-password salts and SHALL never be stored or logged in recoverable form. New passwords SHALL be at least 12 characters and SHALL NOT match a built-in list of common passwords.

#### Scenario: Weak password rejected
- **WHEN** an admin sets a user's password to `password1234`
- **THEN** the request is rejected with HTTP 422 and error code `WEAK_PASSWORD`

#### Scenario: Hash only
- **WHEN** the users table is inspected
- **THEN** the password column holds only Argon2id hash strings

### Requirement: Login
The service SHALL authenticate a user by username and password and create a new session on success. A failure SHALL return the same generic error whether the username or the password was wrong, or the account is disabled, and SHALL take about the same time in each case.

#### Scenario: Successful login
- **WHEN** an active user submits correct credentials
- **THEN** the response sets a session cookie and returns the user's username and role

#### Scenario: Unknown user
- **WHEN** a login names a username that does not exist
- **THEN** the response is HTTP 401 with error code `INVALID_CREDENTIALS`, the same as for a wrong password

### Requirement: Login brute-force protection
The service SHALL rate-limit login attempts per source address and per username. After a configurable number of consecutive failures for a username, the service SHALL enforce a growing delay before that username can try again.

#### Scenario: Repeated failures
- **WHEN** a username has 5 consecutive failed logins
- **THEN** further attempts for that username are rejected with HTTP 429 and error code `RATE_LIMITED` until the backoff expires, even if the password is correct

### Requirement: Secure session cookies
Sessions SHALL be identified by a random token of at least 256 bits. The token SHALL be sent only in a cookie named with the `__Host-` prefix, with `HttpOnly`, `Secure`, `SameSite=Strict`, and `Path=/`. The service SHALL store only a hash of the token.

#### Scenario: Cookie attributes
- **WHEN** a login succeeds
- **THEN** the `Set-Cookie` header carries the `__Host-` name prefix, `HttpOnly`, `Secure`, `SameSite=Strict`, `Path=/`, and no `Domain` attribute

#### Scenario: Token not stored in plaintext
- **WHEN** the sessions table is inspected
- **THEN** it holds token hashes, not the cookie values

### Requirement: Session lifetime and revocation
Sessions SHALL expire after a configurable idle timeout and a configurable absolute lifetime. Logout SHALL invalidate the session on the server. Disabling a user or changing their password SHALL invalidate all of that user's sessions.

#### Scenario: Idle expiry
- **WHEN** a session has been unused for longer than the idle timeout
- **THEN** the next request with it returns HTTP 401 `UNAUTHORIZED`

#### Scenario: Logout
- **WHEN** a user logs out and the old cookie value is replayed
- **THEN** the request returns HTTP 401 `UNAUTHORIZED`

#### Scenario: User disabled
- **WHEN** an admin disables a user who has an active session
- **THEN** that user's next request returns HTTP 401 `UNAUTHORIZED`

### Requirement: CSRF protection
Every state-changing web API request (POST, PUT, PATCH, DELETE) SHALL include a CSRF token header that matches the session's token. Its `Origin` header, or `Sec-Fetch-Site` when `Origin` is missing, SHALL show a same-origin request. Otherwise the service SHALL reject it.

#### Scenario: Missing CSRF token
- **WHEN** an authenticated browser sends a job submission without the CSRF header
- **THEN** the response is HTTP 403 with error code `CSRF_FAILED`

#### Scenario: Cross-origin request
- **WHEN** a POST carries `Origin: https://evil.example`
- **THEN** the response is HTTP 403 with error code `CSRF_FAILED`

### Requirement: Role-based authorization
Users with the `user` role SHALL be able to submit and manage only their own jobs. Users with the `admin` role SHALL additionally manage users and machine clients, and view all job metadata and webhook delivery status. Admin endpoints SHALL reject non-admin users.

#### Scenario: Non-admin hits admin endpoint
- **WHEN** a `user`-role session calls the endpoint that creates users
- **THEN** the response is HTTP 403 with error code `FORBIDDEN`

### Requirement: Admin user management
Admins SHALL be able to create users, set or reset their passwords, change roles, and disable or re-enable accounts. The service SHALL prevent the removal or disabling of the last active admin.

#### Scenario: Last admin protected
- **WHEN** the only active admin tries to disable their own account or demote themselves
- **THEN** the request is rejected with HTTP 409 and error code `LAST_ADMIN`

### Requirement: First admin bootstrap
The service SHALL provide an operator command-line action that creates or resets an admin account. It SHALL read the password interactively or from a file, never from a command-line argument. When no admin exists, the web UI SHALL offer no self-registration.

#### Scenario: Bootstrap on empty database
- **WHEN** the operator runs the bootstrap command against a database with no users
- **THEN** an active admin account exists, and the password never appeared in the process arguments or the logs

#### Scenario: No self-registration
- **WHEN** an anonymous visitor looks for a sign-up endpoint
- **THEN** none exists, and only login is reachable without a session

### Requirement: Authentication audit
The service SHALL record audit entries for login success, login failure, logout, password changes, role changes, and account enable or disable events. Each entry SHALL hold the actor, the target, the time, the source address, and the outcome. Audit entries SHALL never contain passwords or tokens.

#### Scenario: Failed login audited
- **WHEN** a login fails
- **THEN** an audit entry with action `auth.login` and outcome `failure` is recorded, without the submitted password
