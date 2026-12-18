# A disposable "server" for the Deployments view: SSH, nginx, PM2, cron and a
# login user whose sudo wants a password. Local testing only.
#
#   docker network create servera-deploy-net
#   docker build -t servera-deploy-rig deploy-rig
#   docker run -d --name servera-deploy-mongo --network servera-deploy-net mongo:7
#   docker run -d --name servera-deploy-test --network servera-deploy-net \
#     -p 127.0.0.1:12231:22 -p 127.0.0.1:12232:8080 servera-deploy-rig
#
# then `cargo test deploy_rig -- --ignored --nocapture`.
FROM node:22-bookworm
RUN apt-get update && apt-get install -y --no-install-recommends \
      openssh-server sudo git nginx cron curl iproute2 util-linux procps \
  && rm -rf /var/lib/apt/lists/* \
  && npm install -g pm2@5 \
  && useradd -m -s /bin/bash deploy \
  && echo 'deploy:deploypass' | chpasswd \
  && echo 'deploy ALL=(ALL) ALL' > /etc/sudoers.d/deploy \
  && mkdir -p /run/sshd /srv/git \
  && rm -f /etc/nginx/sites-enabled/default
COPY sample /opt/sample
COPY start.sh /usr/local/bin/rig-start
RUN sed -i 's/\r$//' /usr/local/bin/rig-start && chmod +x /usr/local/bin/rig-start
CMD ["rig-start"]
