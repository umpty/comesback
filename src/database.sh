set -u
say() { printf '%s\n' "$1"; exit 0; }
tables=0
rows=0
roles=0
add() { tables=$((tables + $1)); rows=$((rows + $2)); }
wait_for() {
  tries=0
  until "$@" > /dev/null 2>&1; do
    tries=$((tries + 1))
    kill -0 "$server" 2> /dev/null || say "failed the server stopped: $(tail -n 1 /tmp/server)"
    [ "$tries" -lt 600 ] || say "failed the server did not start"
    sleep 0.2
  done
}
errors() { grep -E 'ERROR|FATAL|PANIC|error:' /tmp/errors | grep -vE "ERROR: +role \".*\" (does not exist|already exists)$" | head -n 1; }

if [ "$DATABASE" = postgres ]; then
  export POSTGRES_HOST_AUTH_METHOD=trust POSTGRES_DB=restored PGHOST=127.0.0.1 PGUSER=postgres
  env -u PGHOST -u PGUSER docker-entrypoint.sh postgres -c listen_addresses=127.0.0.1 -c fsync=off -c full_page_writes=off > /tmp/server 2>&1 < /dev/null &
  server=$!
  wait_for pg_isready -d restored
  if [ "$FORMAT" = archive ]; then
    pg_restore --no-owner --no-privileges --exit-on-error -d restored > /dev/null 2> /tmp/errors || say "failed $(tail -n 1 /tmp/errors)"
  else
    psql -X -q -d restored > /dev/null 2> /tmp/errors || say "failed $(tail -n 1 /tmp/errors)"
    error=$(errors)
    [ -z "$error" ] || say "failed $error"
    roles=$(grep -oE 'role ".*" does not exist' /tmp/errors | sort -u | wc -l)
  fi
  psql -X -At -d restored -c "SELECT datname FROM pg_database WHERE NOT datistemplate AND datallowconn" > /tmp/databases || say "failed the server does not answer"
  while IFS= read -r database; do
    found=$(psql -X -At -F ' ' -d "$database" -c "SELECT count(*), coalesce(sum((xpath('/row/c/text()', query_to_xml(format('SELECT count(*) AS c FROM %I.%I', n.nspname, c.relname), false, true, '')))[1]::text::bigint), 0) FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace WHERE c.relkind = 'r' AND n.nspname <> 'information_schema' AND n.nspname NOT LIKE 'pg\\_%'" < /dev/null 2> /tmp/errors) || say "failed the tables cannot be read: $(tail -n 1 /tmp/errors)"
    add $found
  done < /tmp/databases
else
  export MYSQL_ALLOW_EMPTY_PASSWORD=1 MARIADB_ALLOW_EMPTY_ROOT_PASSWORD=1 MYSQL_DATABASE=restored MARIADB_DATABASE=restored
  client=$(command -v mariadb || command -v mysql)
  program=mysqld
  command -v mariadbd > /dev/null && program=mariadbd
  docker-entrypoint.sh "$program" > /tmp/server 2>&1 < /dev/null &
  server=$!
  wait_for "$client" -h 127.0.0.1 -u root -e 'SELECT 1' restored < /dev/null
  "$client" -h 127.0.0.1 -u root restored > /dev/null 2> /tmp/errors || say "failed $(grep -v 'a password on the command line' /tmp/errors | tail -n 1)"
  "$client" -h 127.0.0.1 -u root -N -e "SELECT CONCAT('SELECT 1, COUNT(*) FROM \`', REPLACE(table_schema, '\`', '\`\`'), '\`.\`', REPLACE(table_name, '\`', '\`\`'), '\`;') FROM information_schema.tables WHERE table_type = 'BASE TABLE' AND table_schema NOT IN ('mysql', 'sys', 'performance_schema', 'information_schema')" < /dev/null > /tmp/count 2> /tmp/errors || say "failed the server does not answer"
  "$client" -h 127.0.0.1 -u root -N < /tmp/count > /tmp/counted 2> /tmp/errors || say "failed the tables cannot be read: $(tail -n 1 /tmp/errors)"
  while read -r one count; do add "$one" "$count"; done < /tmp/counted
fi
say "loaded $tables $rows $roles"
