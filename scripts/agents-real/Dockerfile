# The real agent CLIs for scripts/agents-real.sh. Network is used only here, to fetch the npm
# packages; the test container runs with --network none (no vendor API is reachable).
FROM node:22-bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends python3 procps ca-certificates git jq \
 && rm -rf /var/lib/apt/lists/*
ARG CLAUDE_CODE=latest
ARG CODEX=latest
ARG GEMINI=latest
RUN npm install -g --no-fund --no-audit "@anthropic-ai/claude-code@${CLAUDE_CODE}" "@openai/codex@${CODEX}" "@google/gemini-cli@${GEMINI}" \
 && npm cache clean --force
RUN useradd -m -s /bin/bash dev
USER dev
WORKDIR /home/dev
