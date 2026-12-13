# Workload launch policy

A parent launches workloads through a policy proxy that governs which images and container settings it can use.

## Language

**Parent**

The application that requests the creation of workload containers.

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

The stack's storage for the proxy socket and audit logs.

**Workload data directory**

The user-owned host directory selected by the operator and approved by the workload policy for read-write access from workloads.
