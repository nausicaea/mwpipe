# LocalAI for the voices step on a rented GPU (docs/voices-guide.md, ADR-0015). It is the image of LocalAI with
# localai-guard.sh before the entrypoint: LocalAI accepts connections from other computers only after the admin
# account of BOOTSTRAP_ADMIN_EMAIL and BOOTSTRAP_ADMIN_PASSWORD exists.
FROM docker.io/localai/localai:v5.2.0-gpu-nvidia-cuda-12@sha256:f60346350d0ee5713062a2c93a24a5fd7d9ef1e3c058c7380ac8fdd5e17757c9

COPY --chmod=0755 localai-guard.sh /usr/local/bin/localai-guard.sh

# The entrypoint of LocalAI starts as root to give the data folders to the user of LocalAI (uid 10001).
ENV LOCALAI_AUTH=true \
    LOCALAI_REGISTRATION_MODE=invite \
    LOCALAI_ADDRESS=0.0.0.0:8080

ENTRYPOINT ["/usr/local/bin/localai-guard.sh"]
