# Spec Delta

## ADDED Requirements

### Requirement: Handwritten flag on the status stream
For a job recorded as handwritten, every `GET /api/sse/status/{traceId}` request the service makes SHALL carry the query parameter `isHandWritten=true`, alongside `projectId` when one was recorded. For any other job the service SHALL NOT send the parameter. The service SHALL NOT send `isHandWritten` on the upload, progress, or download calls.

#### Scenario: Handwritten job
- **WHEN** a job was submitted with `isHandWritten` `true`, and its upload returned `projectId` `1` and `traceId` `A6GR70wnjSr3o`
- **THEN** the service opens `GET /api/sse/status/A6GR70wnjSr3o` with the query parameters `projectId=1` and `isHandWritten=true`

#### Scenario: Printed job
- **WHEN** a job was submitted without `isHandWritten`, or with `false`, and its upload returned `projectId` `1` and `traceId` `A6GR70wnjSr3o`
- **THEN** the status stream request is `GET /api/sse/status/A6GR70wnjSr3o?projectId=1`, with no `isHandWritten` parameter

#### Scenario: Handwritten job without a projectId
- **WHEN** a job was submitted with `isHandWritten` `true` and its upload response had no `projectId`
- **THEN** the status stream request carries `isHandWritten=true` and no `projectId`

#### Scenario: Other gateway calls unchanged
- **WHEN** a job submitted with `isHandWritten` `true` is uploaded, polled for progress, and downloaded
- **THEN** none of the upload, progress, or download requests carries an `isHandWritten` parameter
