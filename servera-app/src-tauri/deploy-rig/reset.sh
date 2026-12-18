#!/bin/sh
# Recreates the throwaway test server, for a clean run.
docker rm -f servera-deploy-test >/dev/null 2>&1
docker run -d --name servera-deploy-test --network servera-deploy-net \
  -p 127.0.0.1:12231:22 -p 127.0.0.1:12232:8080 servera-deploy-rig >/dev/null
sleep 3
