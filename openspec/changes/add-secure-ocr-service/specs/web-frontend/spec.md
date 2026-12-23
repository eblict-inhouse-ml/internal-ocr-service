# Spec Delta

## Purpose

Defines the browser-based interface staff use to run OCR, follow progress, preview and download results, and, for admins, manage users, machine clients, and webhook monitoring, without the browser ever holding gateway credentials.

## ADDED Requirements

### Requirement: Authenticated access to the UI
Every UI page except the login page SHALL require a signed-in user. Visiting a protected page without a valid session SHALL redirect to login. After a successful login, the user SHALL return to the page they first asked for, but only if it is a same-site path.

#### Scenario: Redirect to login
- **WHEN** a signed-out visitor opens the upload page
- **THEN** they are redirected to the login page

#### Scenario: Open redirect blocked
- **WHEN** the login page is opened with a return target of `https://evil.example`
- **THEN** after login the user is sent to the default home page instead

### Requirement: Runtime limits shown to the user
The upload screen SHALL show the current maximum page count, maximum file size, and accepted file types. It SHALL get these values from the backend at runtime, so that a change to `OCR_MAX_PAGES` shows up without rebuilding the frontend.

#### Scenario: Limit change reflected
- **WHEN** the backend is restarted with `OCR_MAX_PAGES=10`
- **THEN** the upload screen states a 10-page maximum after a page reload, with no frontend rebuild

### Requirement: Document upload with validation feedback
Users SHALL be able to choose or drag-and-drop one document and submit it. The UI SHALL reject files over the size limit or of an unaccepted type before uploading. It SHALL also show the backend's specific error for server-side rejections, such as the page limit.

#### Scenario: Page limit error shown
- **WHEN** the backend rejects an upload with `PAGE_LIMIT_EXCEEDED` (pages 25, max 20)
- **THEN** the UI shows a message that the document has 25 pages and the maximum is 20

#### Scenario: Client-side size check
- **WHEN** the user picks a file larger than the maximum upload size
- **THEN** the UI shows a size error and sends no upload request

### Requirement: Live progress display
After submission, the UI SHALL show the job's status as it changes, using the backend's job status stream. Pages processed out of total pages SHALL be shown when available. If the stream disconnects, the UI SHALL reconnect or fall back to periodic refresh.

#### Scenario: Progress updates
- **WHEN** the job moves from `processing` to `queued` with progress 4 of 12, then to `completed`
- **THEN** the UI shows each state in turn, including "4 / 12 pages", and then offers the result

### Requirement: Safe result preview
For a completed job, the UI SHALL show the OCR text output in a read-only preview that supports Bangla script. OCR output SHALL be rendered strictly as text and never interpreted as HTML or markup.

#### Scenario: Markup in OCR output
- **WHEN** the OCR text contains `<script>alert(1)</script>`
- **THEN** the preview displays those characters literally and no script runs

### Requirement: Result download
For a completed job, the UI SHALL offer separate download actions for `txt` and `docx`. Either can be used any number of times.

#### Scenario: Download both formats
- **WHEN** the user downloads `txt` and then `docx` for the same job
- **THEN** both files download, and the job is not resubmitted

### Requirement: Job history
Users SHALL see a paginated list of their own jobs with filename, page count, status, and created time. Each job SHALL open into its detail, progress, and result view.

#### Scenario: Own jobs only
- **WHEN** a `user`-role account opens job history
- **THEN** only jobs owned by that user are listed

### Requirement: Admin screens
Admin users SHALL have screens to manage users (create, reset password, change role, disable), manage machine clients (create, rotate secret, revoke, edit IP allowlist), and view webhook delivery status. Non-admin users SHALL see no admin navigation or pages.

#### Scenario: Secret displayed once
- **WHEN** an admin creates a machine client
- **THEN** the UI shows the secret once with a copy action and a warning that it will not be shown again, and reopening the client later shows no secret

#### Scenario: Non-admin navigation
- **WHEN** a `user`-role account is signed in
- **THEN** admin links are absent, and visiting an admin URL directly shows a not-authorized page

### Requirement: No secrets or tokens in the browser
The frontend SHALL contain no gateway credentials or machine-client secrets, apart from a newly created secret shown once to an admin. The frontend SHALL NOT store session tokens in JavaScript-readable storage.

#### Scenario: Bundle inspection
- **WHEN** the built frontend assets are searched for the gateway API key or secret
- **THEN** neither is found

#### Scenario: No token in storage
- **WHEN** a signed-in user's `localStorage` and `sessionStorage` are inspected
- **THEN** no session token is present

### Requirement: Browser security headers
UI responses SHALL include a restrictive Content-Security-Policy (no inline scripts without a nonce, `frame-ancestors 'none'`), `X-Content-Type-Options: nosniff`, `Referrer-Policy: strict-origin-when-cross-origin`, and a `Permissions-Policy` that disables unused features.

#### Scenario: Framing blocked
- **WHEN** another site tries to embed the UI in an iframe
- **THEN** the browser refuses because of `frame-ancestors 'none'`
