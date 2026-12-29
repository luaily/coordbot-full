# Operate a server

This page shows you how to update, back up, and check a coordbot server that you [host yourself](self-hosting.md).

## Update the server

1. On the server, get the latest version:

   ```bash
   cd coordbot-full
   git pull
   ```

2. Build and install it:

   ```bash
   server/deploy/build-and-install.sh
   ```

The script saves the database and switches to the new version. If the new version doesn't answer, the script goes back to the previous version and its data. The last three versions stay in `/opt/coordbot/releases`.

If you [build on a separate machine](self-hosting.md#build-on-a-separate-machine), run `git pull` and `deploy.sh` on your own computer instead.

## Check the server

See whether the services are running:

```bash
systemctl status coordbot coordbot-tunnel coordbot-backup.timer
```

If you use a reverse proxy, `coordbot-tunnel` is inactive.

Read the latest messages of the server:

```bash
sudo journalctl -u coordbot -n 50
```

## Find files

| Location | Contents |
| --- | --- |
| `/etc/coordbot` | Settings and secrets |
| `/var/lib/coordbot/coordbot.db` | Database |
| `/var/lib/coordbot/backups` | One copy of the database per day, for a week |
| `/opt/coordbot/releases` | Installed versions |

## Back up the server

The server copies its database every day at 04:20 UTC and keeps the newest seven copies. To make a copy now, run the following command:

```bash
sudo systemctl start coordbot-backup
```

> [!IMPORTANT]
> The copies are on the same disk as the database. They help you after a mistake, but not if you lose the machine. To protect against that, copy `/var/lib/coordbot/backups` to another machine regularly.

The copies contain your users' project history. Protect them like the server itself.

## Restore a backup

1. List the copies:

   ```bash
   sudo ls /var/lib/coordbot/backups
   ```

2. Stop the server:

   ```bash
   sudo systemctl stop coordbot
   ```

3. Replace the database with a copy. This permanently deletes everything that happened after the copy was made.

   ```bash
   sudo -u coordbot sh -c 'cd /var/lib/coordbot && rm -f coordbot.db-wal coordbot.db-shm && cp backups/BACKUP_FILE coordbot.db'
   ```

   Replace `BACKUP_FILE` with the name of the copy.

4. Start the server:

   ```bash
   sudo systemctl start coordbot
   ```

## Replace a secret

1. Create a new client secret or private key on the GitHub App's page.
2. On the server, run `sudo coordbot-secrets`. Enter only the secrets that changed, and press `Enter` for the others.

   To replace the private key, enter the path of the new `.pem` file.

3. Delete the old secret on the GitHub App's page.

## Limits

| What | Limit |
| --- | --- |
| Database size at which new projects are refused | 1 GB |
| History per project | 5 MB, oldest removed first |
| Locks per project | 5,000 |
| Live connections per project | 200, and 20 per PC |
| PCs per person | 50 |
| Requests per PC | 120 at once, then 10 per second |

## Remove the server

1. Stop and disable the services:

   ```bash
   sudo systemctl disable --now coordbot coordbot-tunnel coordbot-backup.timer
   ```

2. Delete the files.

   > [!CAUTION]
   > This permanently deletes the database, all of its local copies, and the secrets.

   ```bash
   sudo rm -r /etc/coordbot /var/lib/coordbot /opt/coordbot
   sudo rm /etc/systemd/system/coordbot* /usr/local/sbin/coordbot-secrets
   sudo systemctl daemon-reload
   sudo userdel coordbot
   ```

3. Delete the GitHub App and the tunnel.
