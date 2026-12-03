# Workload launch policy

A parent launches workloads through a policy proxy that governs which images and container settings it can use.

## Language

**Parent**

The application that requests the creation of workload containers.

**Workload**

A container the parent launches under the workload policy.

**Workload policy**

The rules that govern which images the parent can launch, the security settings applied to workloads, and which host paths workloads can mount.

**Policy proxy**

The intermediary that applies the workload policy to the parent's Docker requests.
