import argparse
from collections import Counter
from http.client import HTTPConnection, HTTPException
import json
from pathlib import Path
import shlex
import subprocess
import time
from uuid import uuid4


def request(address, method, path, body=None):
    connection = HTTPConnection(address, timeout=3)
    try:
        headers = {"Content-Type": "application/json"} if body is not None else {}
        data = json.dumps(body) if body is not None else None
        connection.request(method, path, body=data, headers=headers)
        response = connection.getresponse()
        data = response.read()
        if response.status != 200:
            raise AssertionError(
                f"{method} {path}: expected HTTP 200, got {response.status}: {data!r}"
            )
        return json.loads(data) if data else None
    finally:
        connection.close()


def wait_for_server(address):
    deadline = time.monotonic() + 30
    while True:
        try:
            request(address, "GET", "/system/info")
            return
        except (OSError, HTTPException) as error:
            if time.monotonic() >= deadline:
                raise RuntimeError(f"Server did not start at {address}") from error
            time.sleep(0.1)


def run_query(address, definition):
    query_id = request(address, "POST", "/query", {"queryDefinition": definition})
    deadline = time.monotonic() + 30
    while time.monotonic() < deadline:
        status = request(address, "GET", f"/query/{query_id}")["status"]
        if status == "COMPLETED":
            return query_id
        if status == "FAILED":
            error = request(address, "GET", f"/error/{query_id}")
            raise AssertionError(f"Query {query_id} failed: {error}")
        time.sleep(0.1)
    raise RuntimeError(f"Query {query_id} did not finish")


def result_rows(address, query_id):
    rows = Counter()
    for batch in request(address, "GET", f"/result/{query_id}"):
        columns = batch["columns"]
        assert len(columns) == 2, batch
        assert all(len(column) == batch["rowCount"] for column in columns), batch
        rows.update(zip(*columns))
    return rows


def test_container(docker_command, image):
    name = f"isbd-proj3-test-{uuid4().hex[:12]}"
    fixture = Path(__file__).resolve().parents[3] / "pit/tables/types_test/data.csv"
    volume = f"type=volume,source={name},target=/var/lib/isbd"

    def docker(*args, check=True):
        return subprocess.run(
            [*docker_command, *args], check=check, stdout=subprocess.PIPE, text=True, timeout=30
        ).stdout.strip()

    def start_container():
        docker(
            "run", "--detach", "--name", name, "--publish", "127.0.0.1::8080",
            "--mount", f"type=bind,source={fixture},target=/data/types_test.csv,readonly",
            "--mount", volume, image,
        )
        address = docker("port", name, "8080/tcp")
        wait_for_server(address)
        status = docker("exec", name, "cat", "/proc/1/status")
        for field in ("Uid:", "Gid:"):
            effective_id = next(
                line.split()[2] for line in status.splitlines() if line.startswith(field)
            )
            assert effective_id == "10001", status
        return address

    docker("volume", "create", name)
    try:
        address = start_container()
        schema = {
            "name": "types_test",
            "columns": [
                {"name": "varchar_col", "type": "VARCHAR"},
                {"name": "int_col", "type": "INT64"},
            ],
        }
        table_id = request(address, "PUT", "/table", schema)
        table_path = f"/table/{table_id}"
        run_query(address, {
            "sourceFilepath": "/data/types_test.csv",
            "destinationTableName": "types_test",
            "doesCsvContainHeader": True,
            "destinationColumns": ["int_col", "varchar_col"],
        })

        docker("stop", name)
        docker("rm", name)
        address = start_container()
        assert request(address, "GET", "/tables") == [{"tableId": table_id, "name": "types_test"}]
        assert request(address, "GET", table_path) == schema
        assert request(address, "GET", "/queries") == []
        query_id = run_query(address, {"tableName": "types_test"})
        assert result_rows(address, query_id) == Counter([("hello", 1), ("world", 2), ("test", 3)])
        request(address, "DELETE", table_path)
    except Exception:
        print(docker("logs", name, check=False), flush=True)
        raise
    finally:
        docker("rm", "--force", name, check=False)
        docker("volume", "rm", name, check=False)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description="Run the project 3 HTTP tests in Docker.")
    parser.add_argument("--docker", default="docker")
    parser.add_argument("--image", default="isbd-mimuw-db:latest")
    arguments = parser.parse_args()
    docker_command = shlex.split(arguments.docker)
    test_container(docker_command, arguments.image)
    print("Docker test passed with default UID/GID 10001: COPY, SELECT, restart and DELETE.")
