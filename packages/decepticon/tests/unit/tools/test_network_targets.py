"""Target-spec grammar for the scan tool surface (expansion + normalization)."""

from __future__ import annotations

import pytest

from decepticon.tools.network.targets import (
    DEFAULT_MAX_HOSTS,
    MAX_EXPANSION,
    TargetExpansionError,
    expand_target_specs,
    read_target_file,
)


def test_single_host_and_url_collapse_to_host():
    assert expand_target_specs(["app.example.com"]) == ["app.example.com"]
    assert expand_target_specs(["https://app.example.com/path?x=1"]) == ["app.example.com"]


def test_embedded_lists_split():
    assert expand_target_specs(["a.example.com, b.example.com 10.0.0.5"]) == [
        "a.example.com",
        "b.example.com",
        "10.0.0.5",
    ]


def test_cidr_expands_excluding_network_and_broadcast():
    assert expand_target_specs(["10.0.0.0/30"]) == ["10.0.0.1", "10.0.0.2"]


def test_single_address_cidr_yields_itself():
    assert expand_target_specs(["10.0.0.5/32"]) == ["10.0.0.5"]


def test_inclusive_ip_range_expands():
    assert expand_target_specs(["10.0.0.10-10.0.0.12"]) == ["10.0.0.10", "10.0.0.11", "10.0.0.12"]


def test_range_endpoints_must_be_ips():
    # "foo-bar.example.com" is a hostname, not a range.
    assert expand_target_specs(["foo-bar.example.com"]) == ["foo-bar.example.com"]


def test_reversed_range_refuses():
    with pytest.raises(TargetExpansionError):
        expand_target_specs(["10.0.0.10-10.0.0.9"])


def test_mixed_version_range_refuses():
    with pytest.raises(TargetExpansionError):
        expand_target_specs(["10.0.0.1-::1"])


def test_dedupe_is_order_preserving():
    assert expand_target_specs(["10.0.0.5, 10.0.0.5/32, 10.0.0.5"]) == ["10.0.0.5"]


def test_expansion_over_budget_refuses():
    with pytest.raises(TargetExpansionError):
        expand_target_specs(["10.0.0.0/24"], max_hosts=10)


def test_whole_call_budget_counts_expanded_hosts():
    # 254 hosts from the /24; one more single host over the 254 budget refuses.
    with pytest.raises(TargetExpansionError):
        expand_target_specs(["10.0.0.0/24", "10.0.1.1"], max_hosts=254)


def test_over_large_cidr_refuses_rather_than_expanding():
    with pytest.raises(TargetExpansionError):
        expand_target_specs(["0.0.0.0/0"], max_hosts=MAX_EXPANSION)


def test_force_widening_is_a_caller_concern():
    # The cap raise lives in the tool layer; the grammar honors a big budget.
    assert len(expand_target_specs(["10.0.0.0/24"], max_hosts=MAX_EXPANSION)) == 254


def test_default_budget():
    assert DEFAULT_MAX_HOSTS == 256


def test_read_target_file(tmp_path):
    target_file = tmp_path / "targets.txt"
    target_file.write_text("# comment\napp.example.com\n\n10.0.0.0/30\n# more\n", encoding="utf-8")
    assert read_target_file(target_file) == ["app.example.com", "10.0.0.0/30"]
    assert expand_target_specs([f"@{target_file}"]) == ["app.example.com", "10.0.0.1", "10.0.0.2"]


def test_at_file_counts_toward_the_budget(tmp_path):
    target_file = tmp_path / "targets.txt"
    target_file.write_text("10.0.0.0/30\n", encoding="utf-8")
    with pytest.raises(TargetExpansionError):
        expand_target_specs([f"@{target_file}"], max_hosts=1)
