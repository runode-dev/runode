# Docker and Kubernetes

On a Mac or a Windows PC, runode has a Docker engine of its own, with k3s if you
want Kubernetes. It is off until someone enables it. On Linux, use the Docker
that is installed there.

## See what there is first

```sh
docker context ls              # what docker can reach; * marks its default
runode engine status           # runode's own engine; --json to parse
```

If docker already works for the user, use it as it is. Contexts can point at
production: do not run anything that changes a remote engine or a cluster you
did not start unless the user asked for it, and name the context in every
command that writes.

## Use runode's engine

Enabling it downloads up to a few hundred MB and changes how the user's
computer is set up, so ask first:

```sh
runode engine enable           # returns when docker can be used
docker --context runode run --rm hello-world
```

It adds a context called `runode` and becomes docker's default only when docker
had no engine to talk to; `--default` makes it the default anyway. It starts by
itself when docker or kubectl connects and stops after a few idle minutes, so
there is no need to start or stop it around your work. A container that is
running keeps it on: remove the ones you started when you are done.

Published ports open on localhost. On macOS, files under `/Users`, `/Volumes`
and `/tmp` can be mounted with `-v`; on Windows, files on any drive, like
`-v C:\src:/src`. On macOS, a container started with
`--add-host host.docker.internal:host-gateway` reaches servers on the Mac at
`host.docker.internal`, if they listen on all addresses and not only on
localhost. Images for the other architecture run with `--platform linux/amd64`.

## Kubernetes

```sh
runode engine k3s on           # returns when kubectl can be used
docker --context runode build -t shop:dev .
kubectl --context runode apply -f shop.yaml
```

Pods use the images you built without a registry; set `imagePullPolicy` to
`Never` or `IfNotPresent`. NodePort and LoadBalancer services open on localhost
at their own port.

## On Windows

The engine runs in WSL, 2.5.1 or newer. If that is missing, `enable` says which
command installs or updates it; ask the user to run it, as it can need a
restart. docker and kubectl reach the engine only while Runode or its host runs,
published UDP ports do not open, and other computers cannot connect to a
published port.

## When something is wrong

`runode engine status` prints why it could not start, and the ports it could
not open because another program has them. Do not run `runode engine delete`
to fix a problem: it deletes every image, container and volume. Only do so when
the user asks.
