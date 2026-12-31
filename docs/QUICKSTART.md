# Tsubasa UDP relay preview

This archive contains a **fixed-target UDP** client and server for
noncommercial use. Both commands take numeric IP addresses. Keep the
client listener on loopback when serving a local application. One
application UDP socket can use it at a time. These commands do not
offer SOCKS, TUN or a general TCP proxy.

1. Choose a fresh random secret and set the same `TSUBASA_PASSWORD`
   environment variable in both terminals. Keep the secret out of command
   lines, logs and shared configuration files.
2. Start a UDP service on port 9000 on the server machine. Start the
   relay server. The example binds only to loopback.

   ```sh
   ./tsubasa-server -listen 127.0.0.1:15300 -upstream 127.0.0.1:9000 -hybrid -cc -fec
   ```

3. Start the relay client. Send the application's UDP traffic to
   `127.0.0.1:15301`.

   ```sh
   ./tsubasa-client -listen 127.0.0.1:15301 -server 127.0.0.1:15300 -hybrid -cc -fec
   ```

For separate machines, bind the server to a reachable interface and use
its IP with `-server`. Allow UDP port 15300 from your clients only. Change
`-upstream` to the authorized destination. On Windows use the corresponding
`.exe` commands. See `--help` and `--version`. Use Ctrl+C to stop.

This is an experimental build. Verify the archive against SHA256SUMS
before extraction. See LICENSE, NOTICE, THIRD-PARTY.txt and REVISION.txt.
The source and known limitations are at https://github.com/MFSGA/tsubasa-rs.
