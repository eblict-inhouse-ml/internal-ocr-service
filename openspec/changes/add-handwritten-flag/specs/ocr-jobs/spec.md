# Spec Delta

## ADDED Requirements

### Requirement: Handwritten flag on submission
A job submission SHALL accept an optional multipart part named `isHandWritten` next to its single `file` part, in either order. Its value SHALL be exactly `true` or `false`. When the part is absent, the job SHALL be recorded as not handwritten. The flag SHALL be recorded when the job is created and SHALL NOT change afterward.

#### Scenario: Flag sent as true
- **WHEN** a machine client submits a valid 2-page PDF in a `file` part and `true` in an `isHandWritten` part
- **THEN** the response is HTTP 202, and reading the job returns `isHandWritten: true`

#### Scenario: Flag omitted
- **WHEN** a machine client submits a valid PDF with only a `file` part
- **THEN** the response is HTTP 202, and reading the job returns `isHandWritten: false`

#### Scenario: Flag sent as false
- **WHEN** a machine client submits a valid PDF in a `file` part and `false` in an `isHandWritten` part
- **THEN** the response is HTTP 202, and reading the job returns `isHandWritten: false`

#### Scenario: Flag part before the file part
- **WHEN** the `isHandWritten` part (`true`) comes before the `file` part in the multipart body
- **THEN** the submission is accepted exactly as if the parts were in the other order

### Requirement: Submission body shape
The service SHALL reject a submission with HTTP 400 and error code `BAD_REQUEST` when its multipart body has no `file` part, more than one `file` part, more than one `isHandWritten` part, an `isHandWritten` value other than exactly `true` or `false`, or a part with any other name. A rejected submission SHALL NOT create a job or send anything to the gateway.

#### Scenario: Flag value not recognized
- **WHEN** a submission carries `isHandWritten` with the value `yes`, `True`, `1`, or an empty value
- **THEN** the response is HTTP 400 with error code `BAD_REQUEST`, no job is created, and no gateway call is made

#### Scenario: Flag sent twice
- **WHEN** a submission carries two `isHandWritten` parts
- **THEN** the response is HTTP 400 with error code `BAD_REQUEST`

#### Scenario: Unknown part
- **WHEN** a submission carries a `file` part and a part named `email`
- **THEN** the response is HTTP 400 with error code `BAD_REQUEST`

#### Scenario: Flag without a file
- **WHEN** a submission carries only an `isHandWritten` part
- **THEN** the response is HTTP 400 with error code `BAD_REQUEST`

### Requirement: Handwritten flag in the job view
Every job representation the service returns SHALL include `isHandWritten` as a boolean holding the flag recorded at submission. This covers job read, job listing, and job status stream events. Jobs created before the flag existed SHALL report `false`.

#### Scenario: Read and list show the flag
- **WHEN** a client that submitted a job with `isHandWritten` `true` reads that job and lists its jobs
- **THEN** both responses show `isHandWritten: true` for that job

#### Scenario: Status stream events carry the flag
- **WHEN** a client follows the status stream of a job submitted with `isHandWritten` `true`
- **THEN** every event's job JSON has `isHandWritten: true`

#### Scenario: Job from before the change
- **WHEN** a job created before this capability existed is read
- **THEN** it shows `isHandWritten: false`
