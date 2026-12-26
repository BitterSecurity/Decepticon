"""Keep Quantum checkpoint state in the shared Postgres database."""

from pathlib import Path

import yaml

COMPOSE = Path(__file__).resolve().parents[1] / "docker-compose.yml"


def test_quantum_state_uses_shared_postgres_not_langgraph_dev_volume() -> None:
    compose = yaml.safe_load(COMPOSE.read_text())
    langgraph = compose["services"]["langgraph"]
    environment = langgraph["environment"]
    if isinstance(environment, list):
        database_uri = next(
            item.split("=", 1)[1]
            for item in environment
            if isinstance(item, str) and item.startswith("DATABASE_URI=")
        )
    else:
        database_uri = environment["DATABASE_URI"]
    assert "@postgres:5432/decepticon_quantum" in database_uri
    mounts = langgraph.get("volumes") or []
    assert not any(str(mount).endswith(":/app/.langgraph_api") for mount in mounts)
    assert "quantum-db-init" in compose["services"]
    assert "quantum-postgres" not in compose["services"]
