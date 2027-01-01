# Network

[Contents](README.md) · [Extensions](extensions.md) · [Disks](extensions-disks.md) · [Settings](settings.md) · [Magyarul](../hu/extensions-network.md)

[Remote connections](#remote-connections) · [Network](#network) · [Phones](#phones) · [Network scan](#network-scan) · [API tester](#api-tester) · [Sockets](#sockets) · [WebSocket](#websocket)

## Remote connections

![Remote connections](../../screenshots/connections.png)

FTP, FTPS, SFTP, SCP, S3 and WebDAV. Saved servers open from the *Servers* button among the drives, and work like a folder: copying, renaming, `F3`, `F4`. A file edited with `F4` is uploaded after each save.

| | |
| --- | --- |
| `Ctrl+F` | list of the connections |
| `Ctrl+N` | a new one |
| `Ctrl+Shift+F` | disconnect |
| Download URL... | a file from the web into the panel |

Names and passwords are in the [vault](settings.md#vault-of-the-extensions-secrets).

| | Default | |
| --- | --- | --- |
| Timeout | 15 s | |
| Keepalive | 30 s | |
| Attempts | 2 | 5 s between them |
| Wait between connections | 1 s | for servers that ban those in a hurry |
| Idle close | 10 min | |
| Passive mode | on | FTP |
| Agent keys, Keyboard-interactive | on | SSH; beside a password or a private key file |
| SCP if there is no SFTP | on | SSH |

A connection that broke is made again by itself, and on FTP and SFTP the transfer goes on where it stopped. Up to four transfers run on one server.

The key of an SSH server is remembered at the first connection. If it changes later, the connection is refused until you press **Forget key**.

`Alt+Enter` shows owner, group and permissions over SSH, and changes them. S3 has no renaming of folders.

## Network

The *Network* button among the drives: mapped drives, network locations, computers and their shares. On Linux it goes through GVfs; the password can be left in the keyring.

## Phones

Phones, cameras and players on MTP have a button of their own while they are plugged in. The phone has to be unlocked and set to file transfer. Some devices do not let files be moved between their folders, there only copying works.

## Network scan

![Map of the network](../images/network-map.png)

**Scan** finds the devices of the local network: name, address, maker, what kind of thing it is, open services, title of its web page. As a list or as a map. It needs no administrator rights. IPv4 only, up to 1022 addresses, and of the ports it tries 27.

A device that is selected has buttons for its web page and its shares. What was there and does not answer any more stays in the list, with the time.

**Ping** runs a number of times or until stopped. **Lookup** takes a name, an IP or a MAC: DNS records, reverse name, maker.

## API tester

![API tester](../../screenshots/api-tester.png)

HTTP requests in the third column, with collections, environments, history and cookies.

| | |
| --- | --- |
| Body | form-data, urlencoded, raw, binary, GraphQL |
| Auth | Basic, Bearer, API key, Digest, OAuth 1.0 and 2.0, AWS Signature, Hawk, JWT; a folder passes it on to what is in it |
| Variables | `{{name}}` anywhere, from the environment, the collection or the global ones; `{{$guid}}` and the like are generated |
| Checks | status, time, headers, a value from the answer; a value can go into a variable too |
| Runner | a whole collection, repeated, with rows from a CSV or JSON file |
| Code | the request as cURL, `fetch`, Python, PowerShell, Go, wget |

Collections of Postman (v2.1) can be imported and exported. Scripts in them are not run, they end up in the description. There is no NTLM and no gRPC.

The workspace is in the [vault](settings.md#vault-of-the-extensions-secrets), the history holds the last 200 requests.

## Sockets

![MQTT](../images/sockets.png)

TCP client and server, UDP, MQTT 3.1.1, and DNS queries to a chosen server. TLS for the TCP and MQTT clients. Data goes out as text with escapes (`\r\n`, `\x01`) or as hex bytes, and everything sent and received is in the log.

The TCP server is for testing: whoever reaches the port can connect to it.

## WebSocket

![WebSocket](../images/websocket.png)

Client for `ws` and `wss` with subprotocols and headers of your own, Socket.IO v4, and a server that can echo what it gets. The server listens on `127.0.0.1` unless another address is given.
