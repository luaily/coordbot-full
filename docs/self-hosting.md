# Host your own server

This page shows you how to run the coordbot server on your own machine. You register a GitHub App, build and install the server, give it a public address, and connect your first project. Plan about 45 minutes.

The server is one small program with an SQLite database. It's free software under the GNU AGPL.

## Before you begin

You need the following:

- A Linux machine that uses systemd, and a user who can run `sudo`. This guide is tested on Debian 13 on x86-64.
- At least 1 GB of memory and 10 GB of free disk space to run the server. To build it on the same machine, use at least 4 GB of memory, or see [Build on a separate machine](#build-on-a-separate-machine).
- A domain name that you control. Browsers and PCs reach the server only over HTTPS.
- A GitHub account that owns the GitHub App.

This guide uses `coordbot.example.com` as the server's address. Replace it with your own everywhere.

> [!IMPORTANT]
> The server listens only on `127.0.0.1`. It relies on a tunnel or a reverse proxy on the same machine for HTTPS. Don't try to expose its port directly.

## Register a GitHub App

The server uses a GitHub App to sign people in and to check who can push to a repository.

1. Open [Register new GitHub App](https://github.com/settings/apps/new) with the account that will own the App.
2. Fill in the form with the following values. Leave everything else as it is.

   | Field | Value |
   | --- | --- |
   | **GitHub App name** | Any unused name, such as `coordbot-example` |
   | **Homepage URL** | `https://coordbot.example.com` |
   | **Callback URL** | `https://coordbot.example.com/callback` |
   | **Expire user authorization tokens** | Selected |
   | **Request user authorization (OAuth) during installation** | Not selected |
   | **Enable Device Flow** | Not selected |
   | **Webhook** > **Active** | Not selected |
   | **Repository permissions** > **Metadata** | **Read-only**, and nothing else |
   | **Where can this GitHub App be installed?** | **Any account** |

3. Optional: Under **Account permissions**, set **Email addresses** to **Read-only**. The server can then find the Gravatar picture of people whose GitHub address is private.
4. Click **Create GitHub App**.
5. Note the **Client ID** and the App's name in its public address, `https://github.com/apps/APP_NAME`.
6. Click **Generate a new client secret** and keep the page open. GitHub shows the secret only once.
7. Under **Private keys**, click **Generate a private key**. Your browser downloads a `.pem` file.

> [!WARNING]
> The client secret and the private key are passwords. Store them only on your server. Never commit them or paste them into a chat.

## Build and install the server

1. On the server, install the build tools:

   ```bash
   sudo apt update
   sudo apt install build-essential curl git openssl
   ```

2. Install Rust with [rustup](https://rustup.rs/):

   ```bash
   curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
   ```

3. Download the source code:

   ```bash
   git clone https://github.com/luaily/coordbot-full
   cd coordbot-full
   ```

4. Build and install the server:

   ```bash
   server/deploy/build-and-install.sh
   ```

   The first build takes several minutes. At the end, the output is `coordbot VERSION is running.`

The script creates a `coordbot` system user, installs the systemd services, and starts the server. Sign-in is still off.

## Configure the server

1. Open the settings file:

   ```bash
   sudoedit /etc/coordbot/server.env
   ```

2. Set the following values, and then save the file:

   - `COORDBOT_URL`: your server's address, such as `https://coordbot.example.com`, without a path or a final slash. Leave the `#` at the start of the line. A later step removes it.
   - `COORDBOT_REPO_OWNERS`: the GitHub accounts whose repositories can use the server, separated by commas, such as `alice,my-team`. To accept all accounts, use `*`.
   - `COORDBOT_GITHUB_APP`: the App's name from its public address.
   - `COORDBOT_GITHUB_CLIENT_ID`: the App's client ID.

> [!CAUTION]
> If you set `COORDBOT_REPO_OWNERS` to `*`, anyone with a GitHub repository can store data on your server.

## Give the server a public address

Choose one of these options:

- **Cloudflare Tunnel:** you don't open any ports, and your server's address stays private. Your domain must use Cloudflare.
- **Reverse proxy:** you use nginx or Caddy, and open ports 80 and 443.

### Use a Cloudflare Tunnel

1. On the server, install `cloudflared` from [Cloudflare's package repository](https://pkg.cloudflare.com/).
2. In the Cloudflare dashboard, create a tunnel that is managed from the dashboard.
3. Add a public hostname to the tunnel. Use `coordbot.example.com` as the hostname and `http://127.0.0.1:8787` as the service.
4. Copy the tunnel's token. You enter it in [Add the secrets](#add-the-secrets).

Don't run the `cloudflared service install` command that the dashboard shows. coordbot brings its own service for the tunnel.

### Use a reverse proxy

First, point the DNS record of `coordbot.example.com` to your server.

The proxy must do three things:

- Serve HTTPS with a valid certificate.
- Pass WebSocket connections through.
- Set the `CF-Connecting-IP` header to the visitor's address, and overwrite any value that the visitor sent. The server uses this header to limit how often each address can try to sign in. Without it, all visitors share one limit.

For Caddy, which gets a certificate on its own, use this `Caddyfile`:

```text
coordbot.example.com {
    reverse_proxy 127.0.0.1:8787 {
        header_up CF-Connecting-IP {remote_host}
    }
}
```

For nginx, use this server block, and get a certificate with a tool such as [Certbot](https://certbot.eff.org/):

```nginx
server {
    listen 443 ssl;
    server_name coordbot.example.com;
    ssl_certificate     /etc/letsencrypt/live/coordbot.example.com/fullchain.pem;
    ssl_certificate_key /etc/letsencrypt/live/coordbot.example.com/privkey.pem;

    location / {
        proxy_pass http://127.0.0.1:8787;
        proxy_http_version 1.1;
        proxy_set_header Host $host;
        proxy_set_header CF-Connecting-IP $remote_addr;
        proxy_set_header Upgrade $http_upgrade;
        proxy_set_header Connection "upgrade";
        proxy_read_timeout 1h;
    }
}
```

## Add the secrets

1. Copy the App's `.pem` file to your home folder on the server. Run this on the computer that downloaded it:

   ```bash
   scp PEM_FILE USER@SERVER:
   ```

   Replace the following:

   - `PEM_FILE`: the path of the downloaded `.pem` file.
   - `USER@SERVER`: your SSH login on the server.

2. On the server, start the script that stores the secrets:

   ```bash
   sudo coordbot-secrets
   ```

3. Answer its questions. What you paste isn't shown. To skip a question, press `Enter`.

   - **GitHub App client secret:** paste the secret from the App's page.
   - **Path of the GitHub App's .pem file:** press `Enter` to use the file in your home folder.
   - **Discord application client ID:** skip it, or see [Turn on sign-in with Discord](#turn-on-sign-in-with-discord).
   - **Cloudflare tunnel token:** paste the token, or skip it if you use a reverse proxy.

   The output includes `coordbot is running, with sign-in on.`

4. Delete the `.pem` file from your home folder. The server has its own copy.

## Check the server

1. Check that the server answers through its public address:

   ```bash
   curl https://coordbot.example.com/healthz
   ```

   The output is `ok`.

2. Open the address in a browser and sign in with GitHub.

## Connect your first project

1. Open `https://github.com/apps/APP_NAME/installations/new` and install the App on your repository. Replace `APP_NAME` with your App's name.
2. In your clone of the repository, connect your PC:

   ```bash
   coordbot connect https://coordbot.example.com
   ```

For the remaining steps, see the [Quickstart](quickstart.md#connect-your-pc).

## Turn on sign-in with Discord

This is optional. It lets people sign in with a Discord account that they linked before.

1. Create an application in the [Discord Developer Portal](https://discord.com/developers/applications).
2. On its **OAuth2** page, add the redirect `https://coordbot.example.com/callback/discord`, and save it.
3. Copy the client ID and the client secret. You don't need a bot.
4. On the server, run `sudo coordbot-secrets` again. Press `Enter` for everything except the two Discord questions.

## Build on a separate machine

If the server has little memory, build on another Linux machine and send only the finished program. The other machine must have the same processor type and a glibc version that isn't newer than the server's.

You need SSH access from your own computer to both machines, and `rsync` on your computer and the build machine. Your user on the server must be able to run `sudo` without a password.

1. Install Rust and the build tools on the build machine.
2. In a clone of the repository on your own computer, build, test, and install:

   ```bash
   server/deploy/deploy.sh BUILD_MACHINE SERVER
   ```

   Replace the following:

   - `BUILD_MACHINE`: the SSH login of the machine that builds, such as `user@build.example.com`.
   - `SERVER`: the SSH login of the coordbot server.

3. Continue with [Configure the server](#configure-the-server).

## Server settings

The settings are in `/etc/coordbot/server.env`. After you change one, restart the server:

```bash
sudo systemctl restart coordbot
```

| Setting | Description |
| --- | --- |
| `COORDBOT_URL` | The address that people open. Without it, sign-in is off. |
| `COORDBOT_LISTEN` | The local address and port. The default is `127.0.0.1:8787`. It must be a loopback address. |
| `COORDBOT_REPO_OWNERS` | The GitHub accounts whose repositories can use the server. |
| `COORDBOT_GITHUB_APP` | The GitHub App's name in its public address. |
| `COORDBOT_GITHUB_CLIENT_ID` | The GitHub App's client ID. |
| `COORDBOT_GITHUB_SECRET_FILE` | The file that holds the client secret. |
| `COORDBOT_GITHUB_KEY_FILE` | The file that holds the App's private key. |
| `COORDBOT_DISCORD_CLIENT_ID` | Optional: a Discord application's client ID. |
| `COORDBOT_DISCORD_SECRET_FILE` | Optional: the file that holds that application's client secret. |

> [!WARNING]
> Never set `COORDBOT_DEV` on a public server. It turns on test accounts.

## If you change the code

The AGPL requires you to offer the source of a changed version to the people who use it. Every page of the website links to the source. Before you build, set `repository` in `server/Cargo.toml` to the public address of your version.

## What's next

- [Operate a server](operate-server.md): updates, backups, and logs.
- [Security](security.md): what the server stores.
