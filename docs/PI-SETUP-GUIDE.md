# ShiftVault Connector on a Raspberry Pi: setup guide

This guide takes you from a blank SD card to watching your printers from anywhere in the world. No Linux experience needed. You copy and paste a few lines, and everything else is clicking.

**Time needed:** about 45 minutes, plus waiting for your domain name to activate (usually under an hour, occasionally longer).

---

## What you are building

```
Your printers ──(home network)──> Raspberry Pi running ShiftVault Connector ──(Cloudflare Tunnel)──> https://printers.yourdomain.com
                                                                                                       (you sign in from phone / PC)
```

- The Pi sits at home, reads your printers exactly like the ShiftVault Desktop app does, and shows them on a web page.
- The Cloudflare Tunnel makes that page reachable from anywhere **without opening any ports on your router**.
- You sign in with a **username and password you choose**. Nobody else can see your printers or cameras.
- It is **view only**: progress, time left, temperatures and camera pictures. It cannot control your printers.

---

## What you need

| Item | Notes |
|---|---|
| Raspberry Pi **3, 4 or 5** | A Pi 4 (2 GB or more) is ideal. A Pi 3 works for a few printers. |
| microSD card, 16 GB or bigger | Use a decent brand (SanDisk, Samsung, Kingston). |
| Power supply for your Pi model | The official one is best. Cheap supplies cause random crashes. |
| Ethernet cable (recommended) or Wi-Fi | Cable is more reliable, especially for cameras. A Pi 3 only does 2.4 GHz Wi-Fi. |
| A PC with an SD card reader | To write the card. |
| A **domain name** | **Required** for access from outside your home. About the price of a coffee per year. Step 1 below. |
| A free Cloudflare account | Step 2 below. |
| Your printers already added in **ShiftVault Desktop** | The Pi copies the list from there. |

---

## Step 1. Get a domain name (required)

The tunnel needs a web address that belongs to you, such as `printers.mydomain.com`. A basic domain is cheap and you do not need hosting or email with it.

1. Go to **one.com** (a cheap, popular registrar) and search for a name you like.
2. Pick the cheapest ending you are happy with. Your choice does not matter for this, and `.com`, `.co.uk` and `.net` all work. First-year deals are often very cheap, so check the renewal price.
3. Buy **just the domain**. Skip hosting, email and any extras they offer.

You can use any registrar. If you already own a domain, use that.

---

## Step 2. Add your domain to Cloudflare (free)

Cloudflare needs to look after your domain's DNS so the tunnel can attach to it.

1. Create a free account at **dash.cloudflare.com**.
2. Click **Add a domain** (sometimes shown as **Onboard a domain**) and type the domain you bought.
3. Choose the **Free** plan.
4. Cloudflare shows you **two nameservers**, which look like `something.ns.cloudflare.com`. Keep this page open.
5. Log in to your registrar. At one.com, open **Control Panel**, then **Domains**, pick your domain and find **Nameservers** (sometimes under DNS settings). Switch from the default nameservers to **custom nameservers** and enter the two Cloudflare ones. Save.
6. Back in Cloudflare, click **Check nameservers now**. It can take from a few minutes to a few hours. You will get an email when the domain shows **Active**. You can carry on with the Pi in the meantime.

---

## Step 3. Download Raspberry Pi Imager

Raspberry Pi Imager is the official free tool that writes the operating system onto your SD card.

1. On your PC go to **raspberrypi.com/software**.
2. Download **Raspberry Pi Imager for Windows**, run the installer, and open it.

---

## Step 4. Write the operating system to the SD card

**Which image to choose: Raspberry Pi OS Lite (64-bit).** "Lite" is the version with no desktop, sometimes called headless. It is the right choice because it is smaller, uses less memory and is more reliable for a device that runs all day with no screen. **64-bit** is required and works on the Pi 3, 4 and 5.

1. Put the microSD card in your PC.
2. In Imager, click **Choose Device** and pick your Pi model.
3. Click **Choose OS**, then **Raspberry Pi OS (other)**, then **Raspberry Pi OS Lite (64-bit)**.
4. Click **Choose Storage** and pick your SD card. **Check you picked the card and not another drive: everything on it will be erased.**
5. Click **Next**. When asked about OS customisation, click **Edit Settings**. This is where you set up the Pi so it works without a screen or keyboard:
   - **Hostname:** `shiftvault`. This lets you reach the Pi at `shiftvault.local`.
   - **Username and password:** choose a username (for example `pi` or your name) and a password. **Write them down**, because you need them in Step 6.
   - **Wi-Fi** (skip this if using a cable): enter your network name and password, and set the correct **country**.
   - **Locale / time zone:** set your own.
   - **Services** tab: tick **Enable SSH** and choose **Use password authentication**.
6. Click **Save**, then **Yes** to apply the settings, then **Yes** to erase and write the card. It takes a few minutes. Wait for "Write Successful" and then remove the card.

---

## Step 5. Start the Pi

1. Put the SD card in the Pi.
2. Plug in the Ethernet cable (if using one) and then the power.
3. Wait **3 minutes**. The first start takes longest because the Pi sets itself up.

---

## Step 6. Connect to the Pi

1. On your PC, press the **Windows key**, type **Terminal** (or **PowerShell**) and open it.
2. Type this, replacing `yourusername` with the username from Step 4, and press Enter:

```powershell
ssh yourusername@shiftvault.local
```

3. The first time, it asks `Are you sure you want to continue connecting?`. Type **yes** and press Enter.
4. Type your password and press Enter. **Nothing appears as you type, which is normal.**
5. You are in when you see a line ending in `$`, like `yourusername@shiftvault:~ $`.

**If `shiftvault.local` is not found:** log in to your router, find the device called `shiftvault` in its device list, and use its IP address instead, for example `ssh yourusername@192.168.1.50`. Also check that your PC is on the same network as the Pi.

---

## Step 7. Install the ShiftVault Connector

Copy this whole line, paste it into the terminal window (right-click pastes in the Windows Terminal) and press Enter:

```bash
curl -fsSL https://github.com/danchappers/shiftvault-connector/releases/latest/download/install-pi.sh | sudo bash -s -- https://github.com/danchappers/shiftvault-connector/releases/latest/download/shiftvault-connector-linux-arm64
```



It takes a minute or two. When it finishes you see something like:

```
Done. Open this on a phone or PC on your home network:
    http://shiftvault.local:8787
```

You can close the terminal window for now. The connector keeps running by itself and starts again after power cuts.

---

## Step 8. Choose your username and password

1. On a PC or phone **connected to your home network**, open a browser and go to **http://shiftvault.local:8787**.
2. You see the **Welcome** page. Choose the **username and password you will use to open your printers from anywhere**. This is a new login just for this dashboard, and it can be different from your ShiftVault login. **Pick a strong password**, because once the tunnel is set up it is the only thing protecting your cameras.

For safety, this first-time setup only works from your home network. It is refused if someone tries it through the internet link.

---

## Step 9. Send your printers from ShiftVault Desktop

1. On the connector page, press **Pair with desktop**. A code like `K7MQ-4XWD` appears. It is valid for 10 minutes.
2. In **ShiftVault Desktop**, go to **Printers**, then **My printers**, then **Remote viewing**.
3. Enter the connector address, `shiftvault.local`, and the code. Press **Pair and send printers**.
4. Back in your browser the printers appear within a few seconds, with status and camera pictures.

Pairing is only needed once. After that, whenever you add, edit or delete a printer in ShiftVault Desktop, the Pi gets the change automatically. There is also a **Sync now** button.

Your printer access codes are encrypted on their way from your PC to the Pi, and are stored on the Pi in a file only the connector service can read.

---

## Step 10. Make it reachable from anywhere (Cloudflare Tunnel)

Your domain must show **Active** in Cloudflare first (Step 2).

1. Go to **one.dash.cloudflare.com** and sign in. This is **Zero Trust**, Cloudflare's free tunnel service. The first time, it asks you to choose a team name (anything works) and select the **Free** plan. Cloudflare may ask for a payment card to confirm your identity even on the free plan, and you are not charged.
2. In the left menu go to **Networks**, then **Tunnels**, then **Create a tunnel**.
3. Choose **Cloudflared** and click **Next**. Name it `shiftvault-pi` and click **Save tunnel**.
4. Under **Choose your environment**, pick **Debian**, then **arm64-bit**. Cloudflare shows a box of commands.
5. Click the **copy** button on the **last** command in that box. It starts with `sudo cloudflared service install` followed by a long code. Go back to your Pi terminal (Step 6 shows how to open it), paste it and press Enter. If the install fails with `cloudflared: command not found`, run **all** the commands in the box from top to bottom instead.
6. Back in Cloudflare, after a few seconds the **Connectors** list at the bottom shows your Pi as **Connected**. Click **Next**.
7. On **Public hostnames** (Cloudflare may call this **Published application routes**), click **Add a public hostname** and fill in:
   - **Subdomain:** `printers` (or whatever you like)
   - **Domain:** pick your domain
   - **Service type:** `HTTP`
   - **URL:** `localhost:8787`
8. Click **Save**.

Cloudflare's dashboard changes its wording and layout from time to time. If a button is not where this guide says, look for the same words nearby.

---

## Step 11. Open your printers from anywhere

On your phone (turn Wi-Fi off to prove it works from outside), open:

**https://printers.yourdomain.com**

Sign in with the username and password from Step 8. Cameras refresh about every 5 seconds, and printers only stream pictures while the page is open. Tip: add the page to your phone's home screen for one-tap access.

---

## Looking after it

**Check it is running** (in an SSH session, see Step 6):

```bash
sudo systemctl status shiftvault-connector
```

**See what it is doing** (press Ctrl+C to stop watching):

```bash
sudo journalctl -u shiftvault-connector -f
```

**Update to a newer version:** run the Step 7 command again. Your printers and login are kept.

**Forgot your dashboard password:**

```bash
sudo systemctl stop shiftvault-connector
sudo -u shiftvault SV_DATA_DIR=/var/lib/shiftvault-connector /usr/local/bin/shiftvault-connector reset-login
sudo systemctl start shiftvault-connector
```

Then open **http://shiftvault.local:8787** at home and choose a new username and password. Your printers stay as they are.

**Restart or shut down the Pi safely:**

```bash
sudo reboot
sudo shutdown -h now
```

---

## Troubleshooting

| Problem | What to try |
|---|---|
| `shiftvault.local` not found | Use the Pi's IP address from your router. Check your PC and the Pi are on the same network. |
| Page works at home but not at the `https://` address | In Cloudflare, check the tunnel shows **Connected**, that the hostname points at `localhost:8787` with service type **HTTP**, and that your domain is **Active**. |
| `https://` address shows a Cloudflare 502 error | The connector is not running. Run the status command above. |
| Printer shows **Offline** | The Pi must be able to reach the printer on the home network. Open ShiftVault Desktop, check that **Test** passes for that printer, then press **Sync now**. Bambu printers need their access code and serial number. Anycubic printers must be in LAN Mode. |
| Camera is blank or says an error | Only one viewer is allowed at a time on some printers. Close the camera in Bambu Studio or Handy, or in ShiftVault Desktop, and give it a minute. Bambu X1 printers need **LAN Mode Liveview** turned on in the printer's network settings. |
| Forgot the Pi login | Re-flash the SD card (Step 4). Your ShiftVault Desktop printers are untouched, and you pair again. |

---

## Security notes

- Use a **strong, unique password** for the dashboard. Five wrong attempts lock that address out for 15 minutes.
- The dashboard is **read-only**. It cannot change anything on your printers.
- The pairing and setup pages only work from your home network.
- Optional extra layer: Cloudflare **Access** can add its own login (for example a one-time code to your email) in front of the page. It is free for small teams and is configured in the Zero Trust dashboard under **Access**. It is not needed, but suits anyone who wants two locks on the door.
