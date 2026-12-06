//! VMs whose libvirt domain is missing (a restore onto a system disk
//! installed afresh): defined again from the records once their disks are
//! there, with their UUIDs.

use std::time::Duration;

use zendiloos_jobs::JobState;
use zendiloos_kernel::{Actor, RequestContext};

use super::*;
use crate::domain::{DiskBus, OsPreset};
use crate::testing::{FakeVmHost, TestVms, tank};

fn alice() -> Actor {
    Actor { account_id: 1, name: "alice".into() }
}

fn context() -> RequestContext {
    RequestContext::default()
}

async fn finished(test: &TestVms, job: &zendiloos_jobs::Job) -> zendiloos_jobs::Job {
    for _ in 0..400 {
        let now = test.jobs.find(job.id).await.unwrap().unwrap();
        if now.finished_at.is_some() {
            return now;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    panic!("the job did not finish")
}

fn small(name: &str) -> NewVm {
    NewVm {
        settings: VmSettings {
            cpus: 1,
            memory_mib: 256,
            disks: vec![Disk { slot: 0, size_gib: 1, bus: DiskBus::Virtio, location: Location::named("") }],
            ..VmSettings::preset(name, OsPreset::Linux)
        },
    }
}

async fn made(test: &TestVms, name: &str) -> Vm {
    let (view, job) = test.vms.create(small(name), &alice(), &context()).await.unwrap();
    assert_eq!(finished(test, &job).await.state, JobState::Succeeded);
    test.repository.find(&view.vm.id).await.unwrap().unwrap()
}

/// As after a restore onto a system disk installed afresh: libvirt knows
/// no domain, and the pools are not imported.
fn installed_afresh(host: &FakeVmHost) {
    host.domains.lock().unwrap().clear();
    host.uuids.lock().unwrap().clear();
}

#[tokio::test]
async fn a_vm_gets_a_uuid_of_its_own_when_it_is_made() {
    let test = TestVms::new(FakeVmHost::ready());
    let vm = made(&test, "web").await;
    let uuid = vm.uuid.clone().expect("given when made");
    assert!(crate::domain::is_vm_uuid(&uuid), "{uuid}");
    assert_eq!(test.host.uuids.lock().unwrap().get(&vm.id), Some(&uuid), "the domain was defined with it");
    assert_eq!(vm.defined_again_at, None);
}

#[tokio::test]
async fn a_missing_domain_is_defined_again_with_its_uuid_once_its_disks_are_there() {
    let test = TestVms::new(FakeVmHost::ready());
    let vm = made(&test, "web").await;
    let zvols = test.host.zvols.lock().unwrap().clone();
    installed_afresh(&test.host);
    test.host.zvols.lock().unwrap().clear();

    let done = test.vms.define_missing(&context()).await.unwrap();

    assert_eq!(done, DefinedAgain { defined: vec![], missing: 1 });
    let view = test.vms.get(&vm.id, &context()).await.unwrap();
    assert_eq!(view.missing, Some(DomainMissing::Disks { pools: vec!["tank".into()] }));
    assert_eq!(view.state, PowerState::Unknown);

    // Its pool imported.
    *test.host.zvols.lock().unwrap() = zvols;
    let done = test.vms.define_missing(&context()).await.unwrap();

    assert_eq!(done, DefinedAgain { defined: vec!["web".into()], missing: 0 });
    assert_eq!(
        test.host.uuids.lock().unwrap().get(&vm.id),
        vm.uuid.as_ref(),
        "the same machine to its guest"
    );
    let view = test.vms.get(&vm.id, &context()).await.unwrap();
    assert_eq!((view.state, view.missing), (PowerState::ShutOff, None));
    assert!(view.vm.defined_again_at.is_some(), "its UEFI variables and TPM are new here");
    let audited: Vec<_> = test.audit.0.lock().unwrap().iter().map(|entry| entry.action).collect();
    assert!(audited.contains(&"vms.define_again"), "{audited:?}");

    // libvirt set up for it as when the storage was chosen, once.
    let set_up = || test.host.calls().iter().filter(|call| *call == "add_location tank").count();
    assert_eq!(set_up(), 1, "once it was defined again");

    // There now: nothing defined again, and libvirt left as it is.
    let done = test.vms.define_missing(&context()).await.unwrap();
    assert_eq!(done, DefinedAgain::default());
    let defines = test.host.calls().iter().filter(|call| call.starts_with("define again")).count();
    assert_eq!(defines, 3);
    assert_eq!(set_up(), 1);

    let view = test.vms.dismiss_defined_again(&vm.id, &context()).await.unwrap();
    assert_eq!(view.vm.defined_again_at, None, "the note dismissed");
}

#[tokio::test]
async fn vms_of_a_restored_configuration_wait_for_the_plugin_and_their_storage() {
    let test = TestVms::new(FakeVmHost::ready());
    let vm = made(&test, "web").await;
    installed_afresh(&test.host);
    {
        let mut facts = test.host.facts.lock().unwrap();
        facts.installed = false;
        facts.locations.clear();
    }

    let plugin = test.vms.plugin(&context()).await.unwrap();
    assert_eq!((plugin.facts.installed, plugin.recorded), (false, 1));
    assert_eq!(test.vms.define_missing(&context()).await.unwrap().missing, 1);
    let view = test.vms.get(&vm.id, &context()).await.unwrap();
    assert_eq!(view.missing, Some(DomainMissing::NotInstalled));
    assert!(!test.host.calls().iter().any(|call| call.starts_with("define again")), "libvirt is not there");

    // Installed: looked at once more, its storage not there yet.
    let job = test.vms.install(&alice(), &context()).await.unwrap();
    assert_eq!(finished(&test, &job).await.state, JobState::Succeeded);
    let view = test.vms.get(&vm.id, &context()).await.unwrap();
    assert_eq!(view.missing, Some(DomainMissing::Disks { pools: vec!["tank".into()] }));

    let set_up = || test.host.calls().iter().any(|call| call == "add_location tank");
    assert!(!set_up(), "nothing set up for VMs not defined");

    // Its pool imported, the storage's mount with it.
    test.host.facts.lock().unwrap().locations = vec![tank()];
    test.vms.define_missing(&context()).await.unwrap();
    let view = test.vms.get(&vm.id, &context()).await.unwrap();
    assert_eq!((view.state, view.missing), (PowerState::ShutOff, None));
    assert!(set_up(), "libvirt set up for the VMs as when the storage is chosen");
}

#[tokio::test]
async fn a_vm_made_before_learns_its_uuid_and_a_refusal_is_noted() {
    let test = TestVms::new(FakeVmHost::ready());
    let vm = made(&test, "web").await;
    let other = made(&test, "db").await;
    // Made before zendiloOS kept UUIDs: libvirt's is learnt.
    let mut before = test.repository.find(&vm.id).await.unwrap().unwrap();
    before.uuid = None;
    test.repository.update(&before).await.unwrap();
    test.host.uuids.lock().unwrap().insert(vm.id.clone(), "8b45cec4-586f-4885-973a-9e24c63b82fe".into());
    test.host.domains.lock().unwrap().remove(&other.id);
    *test.host.fail_define.lock().unwrap() = Some("error: no OVMF firmware".into());

    let done = test.vms.define_missing(&context()).await.unwrap();

    assert_eq!(done, DefinedAgain { defined: vec![], missing: 1 });
    let learnt = test.repository.find(&vm.id).await.unwrap().unwrap();
    assert_eq!(learnt.uuid.as_deref(), Some("8b45cec4-586f-4885-973a-9e24c63b82fe"));
    let view = test.vms.get(&other.id, &context()).await.unwrap();
    assert_eq!(view.missing, Some(DomainMissing::Failed("error: no OVMF firmware".into())));
    // A VM being worked on is passed by.
    let _busy = test.vms.take_busy(&other.id, "changed").unwrap();
    test.vms.define_missing(&context()).await.unwrap();
    assert!(test.host.domains.lock().unwrap().get(&other.id).is_none());
}

#[tokio::test]
async fn nothing_is_asked_without_vms() {
    let test = TestVms::new(FakeVmHost::default());
    assert_eq!(test.vms.define_missing(&context()).await.unwrap(), DefinedAgain::default());
    assert!(test.host.calls().is_empty());
}
