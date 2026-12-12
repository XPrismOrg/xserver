Xnamespace extension v1.2
=========================

This extension separates clients into several namespaces (a bit similar to
Linux's kernel namespaces), which are isolated from each other. For example,
namespaces have their own selections and clients cannot directly interact
(send messages) or access other client's resources across namespace borders.

The `root` namespace has unrestricted access by default.

Configuration
-------------

Pass `-namespace FILE` to load a configuration at server startup and
enable Xnamespace. Authorized management clients can also create and
manage namespaces at runtime through [X-NAMESPACE 1.2](Xnamespace-protocol.md).

See the [example configuration](../Xext/namespace/ns.conf.example) for the
file format.

Authentication / Namespace assignment
-------------------------------------

Clients can be assigned by their authentication token or by connecting
through a namespace-bound listener. The [xns-listen utility](../utils/xns-listen/README.md)
creates a listener for sandbox launchers.

Flatpak applications
--------------------

Flatpak gives its applications the session's X socket and cookie, so by
the token alone they would land in the root namespace. A namespace with
a `classify` line takes them instead; the server recognises them by the
cgroup Flatpak runs them in:

    # every Flatpak application in a namespace of its own, made from this
    # one: "flatpak.org.example.App", removed with its last client
    namespace flatpak root
      classify flatpak
      grant clipboard.read

    # this application here, by its application id
    namespace editor root
      classify flatpak org.example.Editor
      grant clipboard.read clipboard.write

A line naming the application wins over a template. Only clients that
would otherwise be in the root namespace are moved; a client using a
namespace's own token, or a listener socket, stays where that puts it.
If the generated name is too long or already in use, the server assigns
the application its own namespace with a generated `app.N` name.
The [platform layer](pal.md) uses cgroups for fallback confinement.
When a pidfd shows that the connecting process has exited, the server
assigns the client to the anonymous namespace.

The engine name is what the platform layer reports: `flatpak` and `snap`
on Linux.
