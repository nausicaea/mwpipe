# ADR-0015: Make the admin account of a rented LocalAI before LocalAI accepts connections

- Status: Accepted (the publication of the image is superseded by ADR-0021)
- Date: 2026-12-17

## Context

Users rent a GPU (for example a RunPod pod) for LocalAI, because the voices step runs for hours. The pod has a
public URL. LocalAI 5.2.0 has these properties (from its source and tests of the image):

- Without user authentication and without a key, LocalAI accepts all requests. Its check of the listen address
  does not help: in the pod, LocalAI listens on a private address, and the proxy sends public traffic to it.
- An empty `LOCALAI_API_KEY` (for example a RunPod secret that does not exist) is the same as no key.
- With `LOCALAI_AUTH=true`, the API needs credentials. But the default registration mode is `open`, and the
  first account that registers is the admin, also in the mode `invite`.
- LocalAI has no setting and no command that makes the admin account before the start. A legacy key does not
  stop the first registration.

## Options

1. A static key (`LOCALAI_API_KEY`), and a check after each start. A start with an empty key is open until the
   check.
2. User authentication with registration by invite, and the user registers the admin immediately after the
   first start. A stranger can register first.
3. OIDC with a provider that accepts only the user. This needs the setup of a provider, and the callback URL
   changes with each pod.
4. An image with a script before the entrypoint. The script starts LocalAI on `127.0.0.1`, registers or checks
   the admin account from two RunPod secrets, and only then starts LocalAI for all addresses.

## Decision

We use option 4 (`docker/localai/`). The workflow `localai-image.yml` publishes the image to
`ghcr.io/<owner>/mwpipe-localai`. mwpipe uses a second account with the role `user` and its API key.

## Consequences

- Good: LocalAI accepts no connection from other computers before the admin account of the user exists.
- Good: A missing secret stops the pod. It does not make LocalAI open.
- Good: The key of mwpipe cannot change models, backends or settings.
- Bad: Each start takes some seconds more, because LocalAI starts two times.
- Bad: The script uses the answers of the LocalAI authentication API. A new LocalAI version can change them.
  Renovate updates the base image; test the script with each new version.
