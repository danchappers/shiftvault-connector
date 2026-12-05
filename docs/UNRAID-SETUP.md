# ShiftVault Connector on Unraid

Copy-and-paste only: no Docker Compose, no Composer, nothing to install on Unraid. You build one Docker image from the source files and start it with one command.

You already have Cloudflare and a domain, so this is short.

## 1. Copy the source to Unraid

On your Windows PC the file is:

`ShiftVault Connector\dist\shiftvault-connector-source.tar.gz`

Copy it to your Unraid `appdata` share (for example `\<unraid-ip>\appdata\`) using Windows Explorer.

## 2. Open the Unraid terminal and build the image

Click the `>_` terminal icon at the top right of the Unraid web page (or SSH in as root), then paste these one at a time:

```bash
mkdir -p /mnt/user/appdata/shiftvault-connector-src
```

```bash
tar -xzf /mnt/user/appdata/shiftvault-connector-source.tar.gz -C /mnt/user/appdata/shiftvault-connector-src
```

```bash
cd /mnt/user/appdata/shiftvault-connector-src && docker build -t shiftvault-connector .
```

The build compiles the program and takes roughly 5 to 15 minutes depending on your CPU. It only prints a lot of text. It is finished when you get your prompt back with no red errors.

## 3. Start it

```bash
docker run -d --name shiftvault-connector --restart unless-stopped -p 8787:8787 -v /mnt/user/appdata/shiftvault-connector:/data shiftvault-connector
```

If port 8787 is already used on your server, change the **first** number, for example `-p 8790:8787`, and use that number everywhere below.

Check it started:

```bash
docker logs shiftvault-connector
```

You should see `ShiftVault Connector 0.1.0 listening on http://0.0.0.0:8787`.

Your printers, login and settings are stored in `/mnt/user/appdata/shiftvault-connector` and survive updates.

## 4. Create the login

On a PC or phone **at home**, open `http://<unraid-ip>:8787` and choose a username and password.

## 5. Send your printers from ShiftVault Desktop

1. On the connector page press **Pair with desktop** to get a code.
2. In ShiftVault Desktop go to **Printers**, then **My printers**, then **Remote viewing**.
3. Enter `<unraid-ip>:8787` as the address, plus the code, and press **Pair and send printers**.

## 6. Publish it with your existing Cloudflare Tunnel

In the Cloudflare Zero Trust dashboard open your tunnel, go to **Public hostnames** and add one:

- Subdomain and domain: for example `printers.yourdomain.com`
- Service type: `HTTP`
- URL: `<unraid-ip>:8787` (use the Unraid server's address on your network, not `localhost`, because the tunnel container has its own network)

Then open `https://printers.yourdomain.com` and sign in.

## Updating later

Copy the new `shiftvault-connector-source.tar.gz` over the old one, then run:

```bash
rm -rf /mnt/user/appdata/shiftvault-connector-src && mkdir -p /mnt/user/appdata/shiftvault-connector-src && tar -xzf /mnt/user/appdata/shiftvault-connector-source.tar.gz -C /mnt/user/appdata/shiftvault-connector-src
```

```bash
cd /mnt/user/appdata/shiftvault-connector-src && docker build -t shiftvault-connector . && docker rm -f shiftvault-connector
```

```bash
docker run -d --name shiftvault-connector --restart unless-stopped -p 8787:8787 -v /mnt/user/appdata/shiftvault-connector:/data shiftvault-connector
```

## Forgot the dashboard password

```bash
docker stop shiftvault-connector && docker run --rm -v /mnt/user/appdata/shiftvault-connector:/data shiftvault-connector reset-login && docker start shiftvault-connector
```

Then open the connector at home and choose a new login.

## Notes

- The pairing and setup pages are refused when a request arrives through the tunnel. Do them from a device at home.
- The container needs to reach your printers on the LAN. The default Docker bridge network does this. If a printer shows Offline, check it with **Test** in ShiftVault Desktop first.
- Printers that only allow one camera viewer will clash with the PC app. Close one of them if a camera goes blank.
