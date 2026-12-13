# Browsing Contexts

## Purpose
This document specifies the management of web identities, cookie jars, and SSO sessions across different workspaces.

## Core Concepts
A Browsing Context isolates web state. It acts as a distinct identity container. The system MUST ensure that one Browsing Context does not share cookies, local storage, or session data with another Browsing Context.

## Workspace Independence
The system SHALL bind a default Browsing Context to each workspace. The user MUST be able to operate with different identities in different workspaces simultaneously without interference.

## Cookie Jar Partitions
The system MUST partition the cookie jar based on the Browsing Context ID. Network requests originating from a specific workspace MUST use only the cookie jar associated with that workspace's Browsing Context.

## SSO Persistence
The system SHOULD persist SSO tokens securely within the Browsing Context. When a user restarts the client, the system MUST load the saved Browsing Context and restore the active SSO sessions.

## Global Web Identities
A user MAY define global Browsing Contexts (e.g., "Personal", "Work"). The user MAY assign a global Browsing Context to multiple workspaces. In this case, those specific workspaces SHALL share the web state.

## Data Schema

### BrowsingContext Object
*   **id** (string): A unique UUID for the context.
*   **name** (string): A human-readable label for the context (for example: "Project X Default" or "Work Identity").
*   **storage_path** (string): The absolute path to the local directory holding partition data (cookies, storage, cache). Follows XDG standard: `~/.config/cockpit/browsing_contexts/{id}/`.
*   **is_global** (boolean): True if the context can be shared across multiple workspaces.

### JSON Example
```json
{
  "id": "browse-98765",
  "name": "E-Commerce Project Dev",
  "storage_path": "/home/user/.config/cockpit/browsing_contexts/browse-98765",
  "is_global": false
}
```
