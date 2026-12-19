# Workload launch policy

A parent launches workloads through a policy proxy that governs which images and container settings it can use.

## Language

**Parent**

The application that requests the creation of workload containers. In the OpenHandsSandbox stack, this is the container running Agent Canvas and the coordinating Agent Server.

**Agent Canvas**

The official OpenHands web UI.

**Agent Server**

The backend that serves the conversation API. The parent runs an Agent Server that coordinates conversation runtimes, each of which runs its own Agent Server.

**Conversation runtime**

A sibling workload that executes one OpenHands conversation with its own workspace and persistent runtime data. It joins the parent's dedicated runtime network but receives neither engine socket.

**Workload**

A container the parent launches under the workload policy. It runs as a sibling of the parent on the same host and engine.

**Workload policy**

The rules that govern which images the parent can launch, the security settings applied to workloads, and which host paths workloads can mount.

**Policy proxy**

The intermediary that applies the workload policy to the parent's Docker requests.

**Operator**

The person or automation that starts the stack under the unprivileged Linux account that owns the rootless engine.

**Rootless engine**

The host container engine running under the operator's unprivileged Linux account. It runs the parent and its workloads.

**Engine socket**

The Unix socket provided by the rootless engine for direct access to its API. The policy proxy uses this socket to reach the engine.

**Proxy socket**

The Unix socket provided by the policy proxy for the parent's Docker API requests. Requests through this socket are subject to the workload policy.

**Project storage**

The stack's storage for the proxy socket, audit logs, Canvas settings and conversation state.

**Workload data directory**

The user-owned host directory selected by the operator. For Canvas it defaults to `~/openhands-workspace`; the runtime policy allows approved subpaths, not the entire directory.
