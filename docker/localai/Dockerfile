# LocalAI for the voices step on a rented GPU (docs/voices-guide.md, ADR-0015). It is the image of LocalAI with
# localai-guard.sh before the entrypoint: LocalAI accepts connections from other computers only after the admin
# account of BOOTSTRAP_ADMIN_EMAIL and BOOTSTRAP_ADMIN_PASSWORD exists.
#
# The image also pins the TTS model: the backend omnivoice-cpp of the same LocalAI version, and the model files
# of models.yaml. Keep the version of the backend the same as the version of the base image.
FROM docker.io/localai/localai:v5.3.0-gpu-nvidia-cuda-12@sha256:869debc49d324b910ddd4b3d56540c4daa9218252a353418599633e06c5c4e1b

# A system backend: LocalAI uses it and does not download the latest build. A backend of the same name in
# LOCALAI_BACKENDS_PATH replaces it (the guard warns about this).
COPY --from=docker.io/localai/localai-backends:v5.3.0-gpu-nvidia-cuda-12-omnivoice-cpp@sha256:4b1b0ad60180b5a7162f38d4ab83f8343a3a0ec7de85f6299ff8567173ac6d4d / /var/lib/local-ai/backends/cuda12-omnivoice-cpp/
COPY backends/ /var/lib/local-ai/backends/
COPY models.yaml /etc/localai/mwpipe-models.yaml
COPY --chmod=0755 localai-guard.sh /usr/local/bin/localai-guard.sh

# The entrypoint of LocalAI starts as root to give the data folders to the user of LocalAI (uid 10001).
ENV LOCALAI_AUTH=true \
    LOCALAI_REGISTRATION_MODE=invite \
    LOCALAI_ADDRESS=0.0.0.0:8080 \
    LOCALAI_BACKENDS_SYSTEM_PATH=/var/lib/local-ai/backends \
    LOCALAI_PRELOAD_MODELS_CONFIG=/etc/localai/mwpipe-models.yaml

ENTRYPOINT ["/usr/local/bin/localai-guard.sh"]
