# syntax=docker/dockerfile:1
# Build: docker build -t pista-padel-club examples/padel-club
FROM node:24-alpine
WORKDIR /app
ENV NODE_ENV=production
COPY package.json server.mjs ./
COPY public ./public
RUN mkdir -p /data && chown -R node:node /app /data
USER node
ENV HOST=0.0.0.0
ENV PORT=3000
ENV PRODUCT_DATA_DIR=/data
EXPOSE 3000
VOLUME ["/data"]
HEALTHCHECK --interval=15s --timeout=3s --start-period=15s --retries=3 \
  CMD wget -qO- http://127.0.0.1:3000/readyz >/dev/null 2>&1 || exit 1
CMD ["node", "server.mjs"]
