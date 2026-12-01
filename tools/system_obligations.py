import argparse
from collections import Counter, defaultdict
import hashlib
import json
from pathlib import Path
import re
import subprocess
import sys
import tomllib

import conformance
import conformance_run
from project_proof_scope import clean_revision, file_role, repository_files
from verify_semantics import bridge_contracts, write_evidence


ROOT = Path(__file__).resolve().parents[1]
POLICY = ROOT / "formal/system-obligations.toml"
SEMANTICS = "docs/01-semantics.md"
PROTOCOL = "docs/16-up1-protocol.md"
KNOWN_TOP_DIRS = {
    "crates", "plugins", "hosts", "sdks", "interfaces", "scripts", "examples", "tools",
    "docs", "skills", ".github", ".aoci", ".agents", "benchmarks", "tests", "formal",
}
BLANKET_SCOPES = {"crates/", "plugins/", "hosts/", "sdks/", "interfaces/", "examples/", "tools/", "./", "/"}
LEAN_GENERATED_MODULES = [
    ("crates/cordis/src/lifecycle_generated.rs", "lifecycle", False),
    ("hosts/cordis-compat-node/src/event-dispatch.mjs", "compat_dispatch", True),
    ("plugins/mcp/src/sum.rs", "mcp_integer", True),
    ("crates/cordis-artifact/src/manifest_policy.rs", "plugin_load", True),
]
PROPERTY_WITNESSES = {
    "lifecycle": "decisions",
    "workspace": "workspace",
    "context": "core_context",
    "deployment": "deployment_and_storage",
    "transport": "transport_and_channels",
    "native_retirement": "native_retirement",
    "compat_dispatch": "compat_events",
    "job_outcome": "jobs_e2e",
    "inflight_tool_replacement": "mcp_replacement",
    "mcp_integer": "mcp_integer",
    "plugin_load": "manifest_policy_e2e",
    "authority": "authority_suite",
    "web_lifecycle": "web_wss_and_bindings",
    "http_routing": "http_and_forward_e2e",
    "kv_state_migration": "kv_multilanguage",
    "llm_streaming": "llm_streaming",
    "desktop_window": "desktop_window",
    "observability": "observability",
    "distribution": "installer_and_distribution",
    "language_bindings": "language_bindings_and_examples",
    "examples_acceptance": "language_bindings_and_examples",
    "public_surfaces": "public_surfaces",
}


def required_equal(label, expected, observed):
    expected, observed = set(expected), set(observed)
    missing, extra = sorted(expected - observed), sorted(observed - expected)
    if missing or extra:
        raise ValueError(f"{label}: missing={missing}, unregistered={extra}")


def parse_interface_version(spec):
    match = re.fullmatch(r"([a-z0-9.-]+)@(\d+)\.(\d+)", spec)
    if not match:
        raise ValueError(f"invalid versioned interface identifier: {spec}")
    return match[1], int(match[2]), int(match[3])


def statements(path, pattern, repeated=False):
    rows = {}
    for number, line in enumerate((ROOT / path).read_text(encoding="utf-8").splitlines(), 1):
        match = re.match(pattern, line)
        if match:
            key = match[1]
            if key in rows and not repeated:
                raise ValueError(f"duplicate {key} at {path}:{number}")
            rows.setdefault(key, []).append({"source": f"{path}:{number}", "statement": line})
    return rows


def implementation_files(names):
    files = {}
    unclassified = []
    for name in names:
        path = Path(name)
        top = path.parts[0]
        role = file_role(path)
        if top not in KNOWN_TOP_DIRS and len(path.parts) > 1:
            unclassified.append(name)
        elif role in {"test_or_benchmark", "formal", "documentation"}:
            continue
        elif top in {"crates", "plugins", "hosts", "sdks", "interfaces", "scripts", "examples"} or (
            top not in {"tools", "docs", "skills", ".github", ".aoci", ".agents", "benchmarks", "tests"}
            and (path.suffix in {".rs", ".c", ".cpp", ".py", ".js", ".mjs", ".ts", ".wit", ".sh", ".ps1"}
                 or name in {"Cargo.toml", "Cargo.lock", "rust-toolchain.toml"})
        ) or (name.startswith("tools/release/") or name in {
            "tools/release.py", "tools/build_paths.py", "tools/build_paths.rs", "tools/path-remapping.json"
        }):
            files[name] = role
    if unclassified:
        raise ValueError(f"unclassified implementation directories: {sorted(unclassified)}")
    return files


def service_operations(services):
    operations = {}
    for interface, methods in services.items():
        if not isinstance(methods, dict) or not methods or not all(methods.values()):
            raise ValueError(f"missing operation criteria: {interface}")
        operations.update({f"{interface}/{method}": claim for method, claim in methods.items()})
    return operations


def read_surface(files):
    source = [p for p, role in files.items() if role == "product_source_or_interface"]
    packages = defaultdict(list)
    for p in source:
        if p.endswith(".wit") and "deps" not in Path(p).parts:
            packages[str(Path(p).parent)].append(p)
    inputs = {"rust": [p for p in source if p.endswith(".rs")], "wit": packages}
    result = subprocess.run(["cargo", "run", "--quiet", "--locked", "-p", "cordis-idl",
                             "--example", "verification_surface"], cwd=ROOT, check=True,
                            input=json.dumps(inputs), text=True, stdout=subprocess.PIPE)
    return json.loads(result.stdout)


def check_surface(policy, surface):
    wit = set(service_operations(policy["wit_services"]))
    native_only = set(service_operations(policy["native_services"]))
    if wit & native_only:
        raise ValueError("overlapping WIT and native-only operations")
    required_equal("WIT surface", wit, surface["wit"])
    required_equal("Rust service surface", wit | native_only, surface["native"])
    for key in sorted(wit):
        left, right = surface["wit"][key], surface["native"][key]
        for field in ("asynchronous", "parameters", "param_names", "param_shapes", "return_shape"):
            if left[field] != right[field]:
                raise ValueError(f"{key}: {field}: WIT {left[field]} != Rust {right[field]}")

    declared_events = policy.get("events", {})
    native_events = surface.get("native_events", {})
    wit_events = surface.get("wit_events", {})
    required_equal("public events", declared_events, native_events)
    expected_wit_events = set()
    for key, spec in declared_events.items():
        if not spec.get("accept") or spec.get("kind") not in {"sync", "async"}:
            raise ValueError(f"incomplete event specification: {key}")
        observed = native_events[key]
        if observed["kind"] != spec["kind"]:
            raise ValueError(f"event {key}: kind: policy {spec['kind']} != Rust {observed['kind']}")
        if spec.get("wit"):
            expected_wit_events.add(key)
    required_equal("WIT events", expected_wit_events, wit_events)
    for key in sorted(expected_wit_events):
        left, right = wit_events[key], native_events[key]
        for field in ("kind", "payload"):
            if left[field] != right[field]:
                raise ValueError(f"event {key}: {field}: WIT {left[field]} != Rust {right[field]}")

    declared_builtins = policy.get("runtime_builtins", {})
    observed_builtins = surface.get("builtins", {})
    required_equal("runtime builtins", declared_builtins, observed_builtins)
    native_services = policy["native_services"]
    for key, spec in declared_builtins.items():
        observed = observed_builtins[key]
        expected_methods = sorted(spec.get("methods", []))
        if not expected_methods or expected_methods != sorted(observed["methods"]):
            raise ValueError(f"builtin {key}: methods: policy {expected_methods} != Rust {sorted(observed['methods'])}")
        native_iface = spec.get("native_interface")
        legacy_compat = bool(spec.get("legacy_compat", False))
        if native_iface:
            if native_iface not in native_services:
                raise ValueError(f"builtin {key}: unknown native_interface {native_iface}")
            b_name, b_major, b_minor = parse_interface_version(key)
            n_name, n_major, n_minor = parse_interface_version(native_iface)
            if b_name != n_name or b_major != n_major or b_minor < n_minor:
                raise ValueError(f"builtin {key}: incompatible with SDK interface {native_iface}")
            if b_minor > n_minor and not spec.get("compat_note"):
                raise ValueError(f"builtin {key}: minor version drift over {native_iface} requires compat_note")
            required_equal(f"builtin {key} methods vs {native_iface}", native_services[native_iface], expected_methods)
        elif legacy_compat:
            ops = spec.get("operations", {})
            if not isinstance(ops, dict) or set(ops) != set(expected_methods) or not all(ops.values()):
                raise ValueError(f"builtin {key}: legacy_compat requires non-empty operations criteria for {expected_methods}")
        else:
            raise ValueError(f"builtin {key}: must declare native_interface or legacy_compat")


def verify_source_digests(digests, label):
    if not isinstance(digests, dict) or not digests:
        raise ValueError(f"{label}: missing source_sha256 digests")
    root_resolved = ROOT.resolve()
    for rel_path, expected in digests.items():
        if not isinstance(rel_path, str) or not isinstance(expected, str):
            raise ValueError(f"{label}: malformed source_sha256 entry")
        candidate = (ROOT / rel_path).resolve()
        try:
            candidate.relative_to(root_resolved)
        except ValueError as problem:
            raise ValueError(f"{label}: source_sha256 path escapes repository: {rel_path}") from problem
        if not candidate.is_file():
            raise ValueError(f"{label}: missing source_sha256 file: {rel_path}")
        actual = hashlib.sha256(candidate.read_bytes()).hexdigest()
        if actual != expected:
            raise ValueError(f"{label}: source_sha256 mismatch for {rel_path}")


def read_receipt(path, revision):
    if not path:
        return {}
    report = json.loads(path.read_text(encoding="utf-8"))
    if not revision or report.get("verified_revision") != revision or report.get("status") != "passed":
        raise ValueError(f"expected passed evidence for clean commit {revision}; "
                         f"found {report.get('verified_revision')} ({report.get('status')}) in {path}")
    verify_source_digests(report.get("source_sha256"), str(path))
    return report


def model_evidence(contracts, proof):
    rows = {}
    census = {d["name"]: d["module"] for d in proof.get("declaration_audit", []) if d["theorem"]}
    if proof and (proof.get("imported_module_trust_level") != 0 or proof.get("proof_status") != "passed"
                  or proof.get("bridge_contracts") != contracts or "axiom_audit" not in proof["completed_stages"]):
        raise ValueError("formal evidence differs from the current contracts or kernel audit")
    for c in contracts:
        module = c["module"].removesuffix(".lean")
        if proof and any(census.get(t) != module for t in c["theorems"]):
            raise ValueError(f"missing audited theorem in {module}")
        if c["domain"] in rows:
            raise ValueError(f"duplicate bridge domain: {c['domain']}")
        rows[c["domain"]] = {**c, "model_status": "checked" if proof else "awaiting_evidence"}
    return rows


def scenario_evidence(matrix, report):
    selected, excluded = conformance_run.references(matrix)
    if report:
        if report["upstream_revision"] != conformance_run.UPSTREAM_REVISION:
            raise ValueError("upstream revision mismatch")
        required_equal("upstream case evidence", matrix, report["cases"])
    cases = {}
    for key, row in matrix.items():
        receipt = report.get("cases", {}).get(key, {})
        if key in excluded:
            if report and receipt != excluded[key]:
                raise ValueError(f"{key}: exclusion changed")
            cases[key] = excluded[key]
            continue
        reference = selected[key]
        if report and (receipt.get("status") != "passed"
                       or any(receipt.get(k) != v for k, v in reference.items())):
            raise ValueError(f"{key}: missing matching executed test")
        cases[key] = {**reference, "claim": row[2], "upstream_source": row[1],
                      "status": "observed" if report else "awaiting_evidence"}
    return cases


def verified_properties(proof):
    if not proof:
        return set()
    stages = set(proof["completed_stages"])
    counts = proof["source_observation_cases"]
    controls = proof["negative_controls"]
    observed = proof["mcp_http_observations"]
    sum_cases_rel = "plugins/mcp/tests/sum-cases.json"
    host_generated = set(proof.get("host_generated_files", []))
    source_digests = proof.get("source_sha256", {})
    expected = json.loads((ROOT / sum_cases_rel).read_text(encoding="utf-8"))
    swap = proof["mcp_replacement_observation"]
    retry = swap["client_retry"]
    writes = [["order-1", "v1"], ["order-2", "v2"]]
    obligations = {
        "lifecycle": {"generation", "compiled_bridge", "negative_controls"} <= stages
                     and counts["lifecycle_decisions"] == proof["compiled_input_cases"] > 0
                     and controls["mutated_rust_branch"] == "rejected",
        "workspace": "workspace_graph" in stages and bool(proof["workspace_dependency_certificate"]["checked_lean"]),
        "compat_dispatch": {"generation", "compat_event_dispatch"} <= stages
                           and counts["compat_event_dispatch"] == 4
                           and "hosts/cordis-compat-node/src/event-dispatch.mjs" in host_generated,
        "mcp_integer": {"generation", "mcp_integer_endpoint"} <= stages
                       and sum_cases_rel in host_generated
                       and sum_cases_rel in source_digests
                       and "plugins/mcp/src/sum.rs" in host_generated
                       and observed == [{"id": x["id"], "sum": x["sum"]} for x in expected]
                       and len(observed) == counts["mcp_integer_endpoint"] > 0,
        "inflight_tool_replacement": swap["replacement"] == "succeeded"
            and swap["old_call"]["result"]["isError"] is True
            and "code 4" in swap["old_call"]["result"]["content"][0]["text"]
            and json.loads(swap["new_call"]["result"]["content"][0]["text"]) == {"formatted": "v2:cordis", "version": "0.2.0"}
            and json.loads(retry["response"]["result"]["content"][0]["text"]) == {"formatted": "v2:before", "version": "0.2.0"}
            and swap["writes"] == writes and retry["writes_after"] == writes + [["order-1", "v2"]],
    }
    for key, met in obligations.items():
        if not met:
            raise ValueError(f"{key}: release criterion lacks required evidence")
    return set(obligations)


def verified_witnesses(reports, proof, scenarios_all_observed=False):
    executed = {}
    observations = {}
    for report in reports:
        if report.get("schema") != "cordis-system-witnesses/v1":
            raise ValueError(f"unsupported witness schema: {report.get('schema')}")
        executed.update(report.get("executed_tests", {}))
        for items in report.get("observations", {}).values():
            for obs in items:
                if isinstance(obs, dict) and obs.get("witness"):
                    observations[obs["witness"]] = obs

    def passed(*tests):
        return all(executed.get(t, {}).get("status") == "ok" for t in tests)

    def has_proof():
        return bool(proof and proof.get("proof_status") == "passed")

    receipts = {}

    # 1. Core context (Lean + 174 conformance + epoch/concurrency/plugin_principle)
    if has_proof() and scenarios_all_observed and passed(
        "cordis/epoch_context::epoch_guards_follow_derived_views_and_cannot_be_rebound",
        "cordis/epoch_context::child_scope_owns_its_effects_under_its_own_epoch",
        "cordis/epoch_context::retired_view_reads_its_committed_service_during_cleanup",
        "cordis/epoch_context::admitted_effect_finishes_its_cleanup_handoff_before_retirement",
        "cordis/concurrency::rejected_spawn_records_failure_and_preserves_reconciliation",
        "cordis/concurrency::rejected_effect_cleanup_resumes_original_future_on_dispose",
        "cordis/concurrency::rejected_fiber_cleanup_resumes_original_transition_on_dispose",
        "cordis/concurrency::restart_queued_behind_another_thread_must_not_settle_early",
        "cordis/plugin_principle::extensions_replace_through_declared_dependencies_and_owned_effects",
        "cordis/plugin_principle::composed_extensions_keep_instance_identity_and_parent_ownership",
        "cordis/plugin_principle::registered_inverses_restore_context_state",
        "cordis/plugin_principle::coeffect_views_preserve_parent_metadata_and_registration_realm",
    ):
        receipts["system:context"] = "accepted_criterion"

    # 2. Transport & channels (Lean + cordis-up + cordis-routing + cordis-channels)
    if has_proof() and passed(
        "cordis-up/byte_admission::full_notification_queue_retires_without_waiting_for_a_reverse_reply",
        "cordis-up/byte_admission::data_byte_limit_preserves_reserved_controls_and_fifo",
        "cordis-up/queued_deadlines::cancellation_retracts_a_writer_owned_frame_before_its_first_byte",
        "cordis-up/queued_deadlines::a_partly_written_request_keeps_its_frame_and_then_sends_cancel",
        "cordis-up/queued_deadlines::expired_queued_request_is_retracted_and_releases_its_exports",
        "cordis-up/queued_deadlines::queued_invoke_budget_is_updated_at_the_first_write",
        "cordis-up/rpc_ownership::taking_received_value_preserves_imported_resource_lifetime",
        "cordis-up/rpc_ownership::queued_notification_releases_value_before_waiting_and_cancels_its_commit",
        "cordis-routing/cordis-routing::directory::tests::outgoing_batch_cancellation_observes_first_positive_write",
        "cordis-routing/cordis-routing::directory::tests::release_retire_rollback_and_both_connection_ends_unlink_every_index",
        "cordis-routing/cordis-routing::directory::tests::source_reclaim_preserves_unrelated_routes_and_numbering",
        "cordis-channels/cordis-channels::tests::unauthorized_connection_is_rejected_with_code_9",
        "cordis-channels/cordis-channels::tests::non_monotonic_channel_id_is_rejected_with_code_2",
        "cordis-channels/cordis-channels::tests::exceeding_channel_budget_is_rejected_with_code_8",
        "cordis-channels/cordis-channels::tests::unknown_channel_frame_and_close_are_rejected",
        "cordis-channels/cordis-channels::tests::open_frame_close_and_revoke_close_owned_channels",
    ):
        receipts["system:transport"] = "accepted_criterion"

    # 3. Native retirement (Lean + cordis-abi + cordis-host native)
    abi_layout_ok = passed(
        "cordis-abi/layout::abi_v1_matches_layout_record",
        "cordis-abi/layout::abi_v1_1_extension_matches_layout_record",
    )
    if has_proof() and abi_layout_ok and passed(
        "cordis-abi/boundary::objects_transfer_values_in_both_directions_and_keep_code_leased_during_drop",
        "cordis-abi/boundary::cancellation_releases_the_future_and_its_saved_waker",
        "cordis-abi/boundary::explicit_drop_reports_failure_and_raii_drop_logs_it_after_releasing_the_lease",
        "cordis-host/native::native_library_swap_and_rollback",
        "cordis-host/native::native_retirement_metrics_and_open_handle_policy",
        "cordis-host/native::native_cache_scan_preserves_restart_and_replacement",
        "cordis-host/native::abort_isolates_group",
    ):
        receipts["system:native_retirement"] = "accepted_criterion"

    # 4. Deployment & storage + manage v2 + runtime + data-dir
    manage_v2_ok = passed(
        "cordis-runtime/runtime::management_and_checkpoints_survive_core_restart",
        "cordis-runtime/runtime::rollback_returns_to_previous_version_across_restart",
        "cordis-runtime/runtime::batch_restores_configuration_and_accepts_joint_interface_change",
        "cordis-runtime/runtime::batch_tickets_report_results_and_resubmit_after_core_restart",
        "cordis-runtime/runtime::shutdown_ticket_is_accepted_while_state_export_is_waiting",
        "cordis-runtime/runtime::reload_rediscovers_moved_source_and_keeps_the_running_copy",
    )
    if manage_v2_ok:
        for m in ("add", "configure", "install", "reload", "remove", "replace", "replace_batch", "result", "rollback", "shutdown"):
            receipts[f"service:cordis.manage@2.0/{m}"] = "provider_behavior"
        receipts["service:cordis.runtime@1.3/snapshot"] = "provider_behavior"
        receipts["service:cordis.data-dir@1.0/path"] = "provider_behavior"

    if has_proof() and manage_v2_ok and passed(
        "cordis-runtime/cordis-runtime::storage::tests::interrupted_deployment_restores_code_and_consumed_state_together",
        "cordis-runtime/cordis-runtime::storage::tests::cleanup_error_preserves_the_committed_source_and_base",
        "cordis-runtime/cordis-runtime::storage::tests::write_and_marker_faults_preserve_the_previously_committed_deployment",
        "cordis-runtime/cordis-runtime::storage::tests::checkpoint_roundtrip_validation_and_directory_sync",
        "cordis-runtime/runtime::offline::offline_queries_observe_atomic_commits_and_empty_deployments",
        "cordis-runtime/runtime::confirmation::batch_confirmation_discard_is_persisted_and_published",
        "cordis-supervisor/manager::state_transitions::batch_replacement_preserves_implicit_downstream_state",
        "cordis-supervisor/manager::state_transitions::confirmation_rollback_reports_discarded_dependent_state",
    ):
        receipts["system:deployment"] = "accepted_criterion"

    # 5. MCP formal e2e + MCP service RPC
    if proof and {"mcp_integer", "inflight_tool_replacement"} <= verified_properties(proof):
        receipts["service:cordis.mcp@1.0/register_tool"] = "provider_behavior"
        receipts["service:cordis.mcp-tool@1.0/invoke"] = "provider_behavior"
    mcp_obs = observations.get("mcp_service_rpc", {})
    mcp_rpc_ok = passed("cordis-runtime/mcp_rpc_e2e::mcp_service_rpc_lists_calls_and_enforces_unregister_ownership") and all(
        mcp_obs.get(k) is True for k in ("list_ok", "call_ok", "cross_unregister_blocked", "owner_unregister_ok")
    )
    if mcp_rpc_ok:
        for m in ("list_tools", "call_tool", "unregister_tool"):
            receipts[f"service:cordis.mcp@1.0/{m}"] = "provider_behavior"

    # 6. Jobs e2e
    job_obs = observations.get("job_outcome", {})
    jobs_ok = passed("cordis-runtime/jobs_e2e::jobs_submit_status_cancel_list_isolate_callers_and_survive_restart") and all(
        job_obs.get(k) is True for k in ("completed_ok", "failed_ok", "cancelled_ok", "isolated_ok", "restart_preserved_ok")
    )
    if jobs_ok:
        receipts["system:job_outcome"] = "accepted_criterion"
        for m in ("submit", "status", "cancel", "list"):
            receipts[f"service:cordis.jobs@1.0/{m}"] = "provider_behavior"

    # 7. Storage & Secrets -> authority
    st_obs = observations.get("storage_authority", {})
    storage_ok = passed("cordis-runtime/storage_e2e::storage_put_get_list_delete_isolate_callers_and_survive_restart") and all(
        st_obs.get(k) is True for k in ("isolation_ok", "forged_caller_blocked", "prefix_list_ok", "delete_ok", "restart_preserved_ok")
    )
    if storage_ok:
        for m in ("put", "get", "delete", "list"):
            receipts[f"service:cordis.storage@1.0/{m}"] = "provider_behavior"

    sec_obs = observations.get("secrets_authority", {})
    secrets_ok = passed("cordis-runtime/secrets_e2e::secrets_grants_absent_key_forged_caller_permissions_and_reload") and all(
        sec_obs.get(k) is True for k in ("perm_0644_rejected", "absent_key_none", "unauthorized_code_9", "forged_caller_blocked", "revoke_effective")
    )
    if secrets_ok:
        receipts["service:cordis.secrets@1.0/get"] = "provider_behavior"

    if has_proof() and storage_ok and secrets_ok and mcp_rpc_ok and jobs_ok:
        receipts["system:authority"] = "accepted_criterion"

    # 8. LLM streaming
    llm_obs = observations.get("llm_streaming", {})
    if (
        passed("cordis-runtime/llm_streaming_e2e::llm_complete_and_stream_complete_match_and_release_cancelled_streams")
        and llm_obs.get("sync_content")
        and llm_obs.get("sync_content") == llm_obs.get("stream_content")
        and llm_obs.get("chunks", 0) > 0
        and llm_obs.get("early_cancel_ok") is True
    ):
        receipts["system:llm_streaming"] = "accepted_criterion"
        receipts["service:cordis.llm@1.0/complete"] = "provider_behavior"
        receipts["service:cordis.llm@1.0/stream_complete"] = "provider_behavior"

    # 9. Observability
    obs_log = observations.get("observability", {})
    if passed("cordis-runtime/observability_e2e::console_log_filters_formats_isolates_stderr_and_stops_after_removal") and all(
        obs_log.get(k) is True for k in ("filtered_out", "multiline_observed", "after_remove_silent")
    ):
        receipts["system:observability"] = "accepted_criterion"
        receipts["event:cordis.log@1.0"] = "event_delivery"

    # 10. KV events + freeze + contract + multilanguage
    kv_obs = observations.get("kv_events_freeze", {})
    kv_freeze_ok = (
        passed("cordis-runtime/kv_events_freeze_e2e::kv_changed_event_and_freeze_rejection_follow_realm_and_lifecycle")
        and kv_obs.get("cross_realm_received") == []
        and kv_obs.get("freeze_error_code") == 4
        and kv_obs.get("freeze_emitted_event") is False
        and kv_obs.get("disposable_received") == ["alpha"]
        and kv_obs.get("same_realm_received") == ["alpha", "after-thaw"]
    )
    if kv_freeze_ok:
        receipts["event:kv.changed@1.0"] = "event_delivery"

    kv_contract_ok = passed(
        "cordis-dev/verify::memory_and_file_plugins_pass_real_contract_and_receive_gate_evidence",
        "cordis-dev/verify::contract_violation_and_provider_exit_produce_failure_without_receipt",
    )
    if kv_contract_ok:
        for m in ("finish", "report", "request_state_roundtrip", "stage"):
            receipts[f"service:cordis.contract@1.0/{m}"] = "provider_behavior"
        for m in ("get", "keys", "flush"):
            receipts[f"service:kv@1.0/{m}"] = "provider_behavior"
        if kv_freeze_ok:
            receipts["service:kv@1.0/put"] = "provider_behavior"

    if kv_contract_ok and kv_freeze_ok and passed(
        "cordis-runtime/languages::three_languages_coexist_and_python_typescript_call_each_other",
        "cordis-runtime/languages::rust_counter_continues_across_rust_python_typescript_providers",
    ):
        receipts["system:kv_state_migration"] = "accepted_criterion"

    # 11. Legacy manage@1.1
    leg_obs = observations.get("manage_legacy_v1_1", {})
    if passed("cordis-runtime/manage_legacy_e2e::manage_v1_1_legacy_enforces_grants_install_replace_batch_and_shutdown") and all(
        leg_obs.get(k) is True for k in ("non_legacy_denied", "install_ok", "replace_batch_rollback_ok", "replace_batch_commit_ok", "shutdown_exit_zero")
    ):
        for m in ("install", "replace_batch", "shutdown"):
            receipts[f"service:cordis.manage@1.1/{m}"] = "provider_behavior"

    # 12. Manifest policy & plugin_load (also closes generated:manifest_policy.rs)
    pl_obs = observations.get("plugin_load", {})
    if has_proof() and passed("cordis-runtime/manifest_policy_e2e::manifest_policy_all_branches_and_plugin_load_isolation") and all(
        pl_obs.get(k) is True for k in ("manifest_policy_all_branches_ok", "default_up1_ok", "bad_protocol_rejected", "healthy_sibling_preserved")
    ):
        receipts["system:plugin_load"] = "accepted_criterion"

    # 13. HTTP routing + forward channels + web entry
    http_obs = observations.get("http_and_forward", {})
    if passed("cordis-runtime/http_and_forward_e2e::http_routes_unroute_fallback_streams_web_entry_and_forward_channels") and all(
        http_obs.get(k) is True for k in ("web_entry_ok", "route_ok", "unroute_fallback_ok", "stream_ok", "page_attributes_ok", "forward_channel_ok")
    ):
        receipts["system:http_routing"] = "accepted_criterion"
        receipts["service:cordis.web@1.1/entry"] = "provider_behavior"
        receipts["service:cordis.http@1.0/route"] = "provider_behavior"
        receipts["service:cordis.http@1.0/unroute"] = "provider_behavior"
        receipts["service:cordis.http-handler@1.0/handle"] = "provider_behavior"
        receipts["service:cordis.http-page@1.0/attributes"] = "provider_behavior"
        receipts["service:cordis.byte-stream@1.0/read"] = "provider_behavior"
        for m in ("open", "frame", "close"):
            receipts[f"service:cordis.forward@1.0/{m}"] = "provider_behavior"
        for m in ("frame", "close"):
            receipts[f"service:cordis.forward-receiver@1.0/{m}"] = "provider_behavior"

    # 14. Web deployment bindings & WSS lifecycle
    web_bind_ok = passed(
        "cordis-web-deployment/bindings::isolated_web_owner_registers_and_cleans_its_committed_http_provider",
        "cordis-web-deployment/bindings::full_stack_owner_uses_its_committed_backend_generation_and_http_provider",
        "cordis-web-deployment/lifecycle::removing_owner_releases_its_context_resources",
    )
    if web_bind_ok:
        for m in ("register", "activate", "unregister"):
            receipts[f"service:cordis.web@1.1/{m}"] = "provider_behavior"
    wss_obs = observations.get("web_wss_lifecycle", {})
    if web_bind_ok and passed("cordis-runtime/web_wss_e2e::web_lifecycle_ws_and_wss_handshake_state_and_cleanup") and all(
        wss_obs.get(k) is True for k in ("ws_ok", "wss_ok", "bad_origin_rejected", "disconnect_cleanup_ok")
    ):
        receipts["system:web_lifecycle"] = "accepted_criterion"

    # 15. Installer & distribution
    inst_obs = observations.get("installer_full", {})
    inst_ok = passed("cordis-installer/installer_e2e::installer_remote_install_upgrade_rollback_uninstall_preserves_unrelated_epoch")
    if inst_ok:
        receipts["service:cordis.installer@1.0/list_available"] = "provider_behavior"
        receipts["service:cordis.installer@1.0/list_installed"] = "provider_behavior"
        if all(inst_obs.get(k) is True for k in ("sync_error_preserved", "install_callable", "upgrade_callable", "rollback_restored", "uninstall_unresolvable")):
            for m in ("sync", "install", "upgrade", "rollback", "uninstall"):
                receipts[f"service:cordis.installer@1.0/{m}"] = "provider_behavior"
            if passed(
                "cordis-dev/scaffold::generated_project_uses_sdk_manifest_version_at_development_revision",
                "cordis-dev/scaffold::forwarded_scaffold_builds_and_runs_native_plugins",
                "python-unittest:test_release.py",
            ):
                receipts["system:distribution"] = "accepted_criterion"

    # 16. Language bindings & examples
    ex_obs = observations.get("examples_and_bindings", {})
    ex_ok = (
        passed("cordis-runtime/examples_and_bindings_e2e::examples_and_all_wit_bindings_build_and_verify")
        and ex_obs.get("wit_packages_checked") == 9
        and ex_obs.get("native_example_ok") is True
        and ex_obs.get("web_modules_ok") is True
    )
    if ex_ok and passed("cordis-dev/idl::generated_bindings_preserve_types_and_service_behavior"):
        receipts["system:language_bindings"] = "accepted_criterion"
    if ex_ok and passed("cordis/example:plugins", "cordis/example:readme"):
        receipts["system:examples_acceptance"] = "accepted_criterion"

    # 17. Public surfaces
    ps_obs = observations.get("public_surfaces", {})
    if abi_layout_ok and passed("cordis-runtime/public_surfaces_e2e::public_surfaces_cli_sdks_and_abi_match_declarations") and all(
        ps_obs.get(k) is True for k in ("cli_ok", "sdks_ok", "abi_and_features_ok")
    ):
        receipts["system:public_surfaces"] = "accepted_criterion"

    # 18. Desktop window (macOS real GUI session)
    if passed("cordis-runtime/window::packed_window_recovers_once_with_backend_contexts_and_signature_preserved"):
        receipts["system:desktop_window"] = "accepted_criterion"
        receipts["service:window@1.0/open"] = "provider_behavior"
        receipts["service:window@1.0/close"] = "provider_behavior"
        receipts["event:window.closed@1.0"] = "event_delivery"

    return receipts


def reconcile(requirements, receipts):
    # 每个执行器只为自己实际核对的性质签发结果，逐项比较证据种类。
    for key, kind in receipts.items():
        if key not in requirements or requirements[key]["requires"] != kind:
            raise ValueError(f"unmatched evidence: {key} ({kind})")
    return {key: row for key, row in requirements.items() if key not in receipts}


def expand_property_scopes(key, scopes, files):
    matched = []
    for scope in scopes:
        if (
            not isinstance(scope, str)
            or not scope.endswith("/")
            or scope.startswith("/")
            or ".." in Path(scope).parts
            or scope in BLANKET_SCOPES
        ):
            raise ValueError(f"{key}: invalid scope {scope!r}")
        hits = [path for path in files if path.startswith(scope)]
        if not hits:
            raise ValueError(f"{key}: scope matches no implementation file: {scope}")
        matched.extend(hits)
    return matched


def inventory(formal_path=None, upstream_path=None, witness_paths=None):
    policy = tomllib.loads(POLICY.read_text(encoding="utf-8"))
    if policy["version"] != 1 or len(set(policy["protocol_methods"])) != len(policy["protocol_methods"]):
        raise ValueError("unsupported policy version or duplicate UP/1 method")
    revision = clean_revision(ROOT)
    repository = repository_files(ROOT)
    files = implementation_files(repository)
    clauses = statements(SEMANTICS, r"^\|\s*`([A-Z]+-(?:[A-Z]+-)*\d+)`\s*\|")
    required_equal("numbered clauses", {f"{p}-{n}" for p, limit in policy["kernel_clauses"].items()
                                        for n in range(1, limit + 1)}, clauses)
    protocol = statements(PROTOCOL, r"^\|\s*`([a-z_]+)`\s*\|\s*[^|]+?\b(?:request|notification)\b", repeated=True)
    required_equal("UP/1 method rows", policy["protocol_methods"], protocol)
    surface = read_surface(files)
    check_surface(policy, surface)
    proof = read_receipt(formal_path, revision)
    witness_reports = [read_receipt(p, revision) for p in (witness_paths or [])]
    models = model_evidence(bridge_contracts(), proof)
    matrix = conformance.parse_matrix()
    if not upstream_path:
        if subprocess.check_output(["git", "-C", "cordis", "rev-parse", "HEAD"], cwd=ROOT,
                                   text=True).strip() != conformance_run.UPSTREAM_REVISION:
            raise ValueError("expected the pinned upstream checkout")
        required_equal("upstream specification cases", (r[0] for r in conformance.upstream_cases()), matrix)
    cases = scenario_evidence(matrix, read_receipt(upstream_path, revision))
    applicable_cases = [c for c in cases.values() if c["status"] != "language_specific"]
    scenarios_all_observed = bool(applicable_cases) and all(c["status"] == "observed" for c in applicable_cases)

    properties = policy["property"]
    if {k: v["witness"] for k, v in properties.items() if "witness" in v} != PROPERTY_WITNESSES:
        raise ValueError("property criteria and executable witnesses disagree")

    witnessed = verified_properties(proof)
    witness_receipts = verified_witnesses(witness_reports, proof, scenarios_all_observed)
    for key in list(witness_receipts):
        if key.startswith("system:"):
            witnessed.add(key.removeprefix("system:"))

    links = defaultdict(list)
    models_by_module = defaultdict(list)
    for domain, model in models.items():
        models_by_module[model["module"].removesuffix(".lean")].append(domain)

    for key, row in properties.items():
        if not all(row.get(f) for f in ("claim", "condition", "accept", "paths")):
            raise ValueError(f"incomplete obligation: {key}")
        for path in row["paths"]:
            if path not in files:
                raise ValueError(f"{key}: missing implementation {path}")
            if key not in links[path]:
                links[path].append(key)
        for path in expand_property_scopes(key, row.get("scopes", []), files):
            if key not in links[path]:
                links[path].append(key)
        required_modules = set(row.get("modules", []))
        if required_modules - set(models_by_module):
            raise ValueError(f"{key}: unknown model module")
        row["status"] = "criterion_met" if key in witnessed else "open"

    bridge_links = defaultdict(list)
    for key, row in models.items():
        for path in row["production_paths"]:
            bridge_links[path].append(key)
    requirements = {
        f"system:{k}": {
            "requires": "accepted_criterion",
            **{f: v[f] for f in ("claim", "condition", "accept", "paths")},
            **({"scopes": v["scopes"]} if v.get("scopes") else {}),
        }
        for k, v in properties.items()
    }
    receipts = {f"system:{k}": "accepted_criterion" for k in witnessed}
    receipts.update(witness_receipts)

    spec_evidence = defaultdict(list)
    for key, cells in matrix.items():
        for clause in set(re.findall(r"\b[A-Z]+-(?:[A-Z]+-)*\d+\b", cells[5])) & clauses.keys():
            spec_evidence[clause].append(key)
    for key, locations in clauses.items():
        clauses[key] = {"norm": locations, "scenario_references": spec_evidence[key]}

    behavior = service_operations(policy["native_services"]) | service_operations(policy["wit_services"])
    for key, op in surface["native"].items():
        requirements[f"service:{key}"] = {"requires": "provider_behavior", "accept": behavior[key],
                                          "interface_paths": op["sources"]}
        for path in op["sources"]:
            if f"service:{key}" not in links[path]:
                links[path].append(f"service:{key}")
    for key, op in surface["wit"].items():
        for path in op["sources"]:
            if f"service:{key}" not in links[path]:
                links[path].append(f"service:{key}")
        requirements[f"shape:{key}"] = {"requires": "declaration_agreement", "wit": op, "native": surface["native"][key]}
        receipts[f"shape:{key}"] = "declaration_agreement"
    for key, spec in policy.get("events", {}).items():
        observed = surface["native_events"][key]
        requirements[f"event:{key}"] = {
            "requires": "event_delivery",
            "kind": spec["kind"],
            "accept": spec["accept"],
            "interface_paths": observed["sources"],
        }
        for path in observed["sources"]:
            if f"event:{key}" not in links[path]:
                links[path].append(f"event:{key}")
        if spec.get("wit"):
            wit_ev = surface["wit_events"][key]
            for path in wit_ev["sources"]:
                if f"event:{key}" not in links[path]:
                    links[path].append(f"event:{key}")
            requirements[f"shape:event/{key}"] = {
                "requires": "declaration_agreement",
                "wit": wit_ev,
                "native": observed,
            }
            receipts[f"shape:event/{key}"] = "declaration_agreement"
    for key, spec in policy.get("runtime_builtins", {}).items():
        observed = surface["builtins"][key]
        if spec.get("native_interface"):
            requirements[f"shape:builtin/{key}"] = {
                "requires": "declaration_agreement",
                "runtime": observed,
                "native_interface": spec["native_interface"],
                **({"compat_note": spec["compat_note"]} if spec.get("compat_note") else {}),
            }
            receipts[f"shape:builtin/{key}"] = "declaration_agreement"
            for path in observed["sources"]:
                if f"shape:builtin/{key}" not in links[path]:
                    links[path].append(f"shape:builtin/{key}")
        elif spec.get("legacy_compat"):
            for method, claim in spec["operations"].items():
                op_key = f"{key}/{method}"
                requirements[f"service:{op_key}"] = {
                    "requires": "provider_behavior",
                    "accept": claim,
                    "interface_paths": observed["sources"],
                }
                for path in observed["sources"]:
                    if f"service:{op_key}" not in links[path]:
                        links[path].append(f"service:{op_key}")
    for key, case in cases.items():
        if case["status"] != "language_specific":
            requirements[f"scenario:{key}"] = {"requires": "executed_case", "accept": case["claim"], "source": case["path"]}
            if case["status"] == "observed":
                receipts[f"scenario:{key}"] = "executed_case"
    for key, model in models.items():
        requirements[f"model:{key}"] = {"requires": "model_theorems", "theorems": model["theorems"],
                                        "assumptions": model["assumptions"]}
        if model["model_status"] == "checked":
            receipts[f"model:{key}"] = "model_theorems"

    sources = {p: {"role": role, "obligations": sorted(links[p]), "bridge_references": sorted(bridge_links[p])}
               for p, role in files.items()}
    unassigned = [p for p, row in sources.items() if not row["obligations"]]
    host_generated = set(proof.get("host_generated_files", [])) if proof else set()
    for generated, prop_key, require_host_manifest in LEAN_GENERATED_MODULES:
        if generated not in sources:
            raise ValueError(f"missing Lean-generated module: {generated}")
        requirements[f"generated:{generated}"] = {
            "requires": "generated_module_equivalence",
            "accept": "全部函数来自 Lean 生成器、逐字节核对并通过端到端执行见证",
            "property": prop_key,
            "related": sources[generated],
        }
        if (
            prop_key in witnessed
            and proof
            and generated in proof["source_sha256"]
            and generated in properties[prop_key]["paths"]
            and (not require_host_manifest or generated in host_generated)
        ):
            receipts[f"generated:{generated}"] = "generated_module_equivalence"

    for key, row in properties.items():
        linked_domains = sorted({d for m in row.get("modules", []) for d in models_by_module[m]})
        checked_models = [d for d in linked_domains if models[d]["model_status"] == "checked"]
        pending_models = [d for d in linked_domains if models[d]["model_status"] != "checked"]
        discharged_files = sorted(
            p for p in row["paths"] if f"generated:{p}" in receipts
        )
        row["partial_evidence"] = {
            "checked_models": checked_models,
            "pending_models": pending_models,
            "discharged_generated_files": discharged_files,
        }

    open_items = reconcile(requirements, receipts)
    if (formal_path or upstream_path or witness_paths) and clean_revision(ROOT) != revision:
        raise ValueError("repository changed during evidence reconciliation")
    counts = Counter(k.split(":")[0] for k in requirements)
    remaining = Counter(k.split(":")[0] for k in open_items)
    return {"schema": 1, "revision": revision, "inventory_status": "consistent",
            "system_status": "open" if open_items or unassigned else "closed",
            "properties": properties, "clauses": clauses, "protocol_methods": protocol,
            "operations": surface, "upstream_scenarios": cases, "model_contracts": models,
            "implementation": sources, "unassigned_paths": unassigned, "obligations": requirements,
            "discharged": receipts, "open_obligations": sorted(open_items),
            "outside_implementation": {p: file_role(Path(p)) for p in repository if p not in files},
            "open_by_kind": dict(remaining),
            "by_kind": {k: {"total": n, "met": n - remaining[k], "open": remaining[k]} for k, n in counts.items()}}


def compare(previous, current):
    if previous.get("inventory_status") != "consistent" or previous.get("schema") != current["schema"]:
        raise ValueError("baseline must be a consistent report of the same schema")
    old, new = previous["obligations"], current["obligations"]
    common = old.keys() & new.keys()
    changed = sorted(k for k in common if old[k] != new[k])
    comparable = common - set(changed)
    before, after = set(previous["open_obligations"]), set(current["open_obligations"])
    return {"baseline_revision": previous["revision"], "added": sorted(new.keys() - old.keys()),
            "removed": sorted(old.keys() - new.keys()), "changed": changed,
            "newly_discharged": sorted(comparable & (before - after)), "reopened": sorted(comparable & (after - before))}


def main():
    parser = argparse.ArgumentParser(description="核对系统验证义务、当前证据和实现范围。")
    parser.add_argument("--formal", type=Path)
    parser.add_argument("--upstream-report", type=Path)
    parser.add_argument("--witnesses", type=Path, action="append", default=[], help="系统真机见证收据（可重复）")
    parser.add_argument("--output", type=Path, default=ROOT / "target/system-obligations.json")
    parser.add_argument("--require-assigned", action="store_true", help="要求所有生产实现文件均有明确义务归属")
    parser.add_argument("--require-closed", action="store_true")
    parser.add_argument("--compare", type=Path, help="比较两个版本的义务，单列撤销和改写的条目")
    args = parser.parse_args()
    inputs = [p.resolve() for p in (args.compare, args.formal, args.upstream_report, *args.witnesses) if p]
    if args.output.resolve() in inputs:
        parser.error("报告输出和证据输入需要使用不同路径")
    write_evidence(args.output, {"inventory_status": "running", "system_status": "unknown"})
    try:
        result = inventory(args.formal, args.upstream_report, args.witnesses)
        if args.compare:
            result["delta"] = compare(json.loads(args.compare.read_text(encoding="utf-8")), result)
    except (ValueError, OSError, TypeError, KeyError, RuntimeError, subprocess.CalledProcessError,
            conformance_run.VerificationError, SystemExit) as problem:
        write_evidence(args.output, {"inventory_status": "failed", "system_status": "unknown", "error": str(problem)})
        print(problem, file=sys.stderr)
        return 1
    write_evidence(args.output, result)
    print(f"inventory={result['inventory_status']} system={result['system_status']} "
          f"open={len(result['open_obligations'])} unassigned_paths={len(result['unassigned_paths'])}")
    if args.require_closed and result["system_status"] != "closed":
        return 2
    if args.require_assigned and result["unassigned_paths"]:
        return 2
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
