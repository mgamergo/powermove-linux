//! Read-only Linux HDR presentation probing. This module never changes a
//! compositor or output; it opens a short Wayland connection, reads the
//! color-management globals and output image descriptions, and disconnects.
use anyhow::{Context as _, Result};

pub(crate) const TF_GAMMA22: u32 = 2;
pub(crate) const TF_EXT_LINEAR: u32 = 5;
pub(crate) const TF_ST2084_PQ: u32 = 11;
pub(crate) const TF_HLG: u32 = 13;
pub(crate) const PRIMARIES_BT2020: u32 = 6;
pub(crate) const FEATURE_PARAMETRIC: u32 = 1;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct OutputColorDescription {
    pub primaries: Option<u32>,
    pub transfer: Option<u32>,
    pub min_luminance: Option<f32>,
    pub max_luminance: Option<f32>,
    pub reference_luminance: Option<f32>,
    pub target_min_luminance: Option<f32>,
    pub target_max_luminance: Option<f32>,
}

impl OutputColorDescription {
    /// End-to-end HDR means the output has useful headroom above its reference
    /// white. The floor and ratio exclude marginal numeric differences on SDR panels.
    pub(crate) fn hdr(self) -> bool {
        let Some(reference) = self.reference_luminance else {
            return false;
        };
        // The target volume is the display's own evidence when the compositor
        // reports it. The primary volume maximum cannot speak for a PQ output:
        // the protocol fixes it at min + 10,000 cd/m² whatever the panel
        // reproduces, so without target evidence the peak is unknown and the
        // gate stays closed. Other encodings carry a real volume maximum.
        let peak = if self.transfer == Some(TF_ST2084_PQ) {
            self.target_max_luminance
        } else {
            self.target_max_luminance.or(self.max_luminance)
        };
        let Some(peak) = peak else {
            return false;
        };
        reference > 0. && peak >= 203. && peak > reference * 1.2
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct LinuxHdrProbe {
    pub color_manager_version: Option<u32>,
    pub color_representation_version: Option<u32>,
    pub frog_color_manager_version: Option<u32>,
    pub features: Vec<u32>,
    pub transfer_functions: Vec<u32>,
    pub primaries: Vec<u32>,
    pub outputs: Vec<OutputColorDescription>,
    pub unavailable: Option<String>,
}

impl LinuxHdrProbe {
    fn has(values: &[u32], value: u32) -> bool {
        values.contains(&value)
    }

    pub(crate) fn parametric(self: &Self) -> bool {
        Self::has(&self.features, FEATURE_PARAMETRIC)
    }

    pub(crate) fn bt2020(self: &Self) -> bool {
        Self::has(&self.primaries, PRIMARIES_BT2020)
    }

    pub(crate) fn pq_transfer(self: &Self) -> bool {
        Self::has(&self.transfer_functions, TF_ST2084_PQ)
    }

    pub(crate) fn hlg_transfer(self: &Self) -> bool {
        Self::has(&self.transfer_functions, TF_HLG)
    }

    pub(crate) fn hdr_output(self: &Self) -> bool {
        self.outputs.iter().any(|output| output.hdr())
    }

    /// What the compositor could interpret for one encoded mode before the
    /// presenter itself is considered. GPUI/wgpu presentation wiring is
    /// represented separately by `viewer_model::LinuxOutputSupport`.
    pub(crate) fn compositor_supports(self: &Self, pq: bool) -> bool {
        self.missing(pq).is_empty()
    }

    /// The compositor/output gates missing for one encoded HDR mode, in
    /// dependency order. Presenter wiring is deliberately not included here;
    /// the caller names that separately because it is not a system probe.
    pub(crate) fn missing(self: &Self, pq: bool) -> Vec<&'static str> {
        let mut missing = Vec::new();
        if self.color_manager_version.is_none() {
            missing.push("wp_color_manager_v1");
            return missing;
        }
        if !self.parametric() {
            missing.push("parametric image descriptions");
        }
        if !self.bt2020() {
            missing.push("BT.2020 primaries");
        }
        if pq && !self.pq_transfer() {
            missing.push("ST 2084 PQ transfer");
        }
        if !pq && !self.hlg_transfer() {
            missing.push("HLG transfer");
        }
        if self.outputs.is_empty() {
            missing.push("a Wayland output color description");
        } else if !self.hdr_output() {
            missing.push("an output with HDR headroom");
        }
        missing
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compositor_capability_requires_every_gate() {
        let ready_output = OutputColorDescription {
            primaries: Some(PRIMARIES_BT2020),
            transfer: Some(TF_ST2084_PQ),
            min_luminance: Some(0.0005),
            max_luminance: Some(1000.),
            reference_luminance: Some(203.),
            target_min_luminance: Some(0.0005),
            target_max_luminance: Some(1000.),
        };
        let ready = LinuxHdrProbe {
            color_manager_version: Some(2),
            color_representation_version: Some(1),
            frog_color_manager_version: None,
            features: vec![FEATURE_PARAMETRIC],
            transfer_functions: vec![TF_ST2084_PQ, TF_HLG],
            primaries: vec![PRIMARIES_BT2020],
            outputs: vec![ready_output],
            unavailable: None,
        };
        assert!(ready.compositor_supports(true));
        assert!(ready.compositor_supports(false));

        let sdr_output = LinuxHdrProbe {
            outputs: vec![OutputColorDescription {
                max_luminance: Some(80.),
                reference_luminance: Some(80.),
                target_max_luminance: Some(80.),
                ..ready_output
            }],
            ..ready.clone()
        };
        assert!(!sdr_output.compositor_supports(true));
        assert_eq!(
            sdr_output.missing(true),
            vec!["an output with HDR headroom"]
        );

        let zero_reference = LinuxHdrProbe {
            outputs: vec![OutputColorDescription {
                max_luminance: Some(1000.),
                reference_luminance: Some(0.),
                ..ready_output
            }],
            ..ready.clone()
        };
        assert!(!zero_reference.compositor_supports(true));

        // The protocol fixes a PQ description's primary-volume maximum at
        // min + 10,000 cd/m², so that field alone can never prove headroom.
        let pq_without_target = OutputColorDescription {
            target_min_luminance: None,
            target_max_luminance: None,
            ..ready_output
        };
        assert_eq!(pq_without_target.max_luminance, Some(1000.));
        assert!(
            !pq_without_target.hdr(),
            "a PQ volume maximum says nothing without target evidence"
        );
        // Other encodings carry a real volume maximum, so the target range
        // is only preferred evidence there.
        let hlg_without_target = OutputColorDescription {
            transfer: Some(TF_HLG),
            target_min_luminance: None,
            target_max_luminance: None,
            ..ready_output
        };
        assert!(hlg_without_target.hdr());

        let no_hlg = LinuxHdrProbe {
            transfer_functions: vec![TF_ST2084_PQ],
            ..ready
        };
        assert!(no_hlg.compositor_supports(true));
        assert!(!no_hlg.compositor_supports(false));
        assert_eq!(no_hlg.missing(false), vec!["HLG transfer"]);
    }

    #[test]
    fn live_wayland_probe_is_read_only_and_structured() {
        if std::env::var_os("WAYLAND_DISPLAY").is_none() {
            eprintln!("NOT RUN: WAYLAND_DISPLAY is unset");
            return;
        }
        let probe = probe_wayland();
        eprintln!(
            "wayland color probe: manager {:?}, representation {:?}, frog {:?}, {} outputs, tf {:?}, primaries {:?}, features {:?}",
            probe.color_manager_version,
            probe.color_representation_version,
            probe.frog_color_manager_version,
            probe.outputs.len(),
            probe.transfer_functions,
            probe.primaries,
            probe.features
        );
        for (index, output) in probe.outputs.iter().enumerate() {
            eprintln!(
                "wayland output {index}: primaries {:?}, tf {:?}, luminance min {:?}, max {:?}, reference {:?}",
                output.primaries,
                output.transfer,
                output.min_luminance,
                output.max_luminance,
                output.reference_luminance
            );
        }
        assert_eq!(probe.unavailable, None);
    }
}

#[cfg(target_os = "linux")]
pub(crate) fn probe_wayland() -> LinuxHdrProbe {
    match probe_wayland_inner() {
        Ok(probe) => probe,
        Err(error) => LinuxHdrProbe {
            unavailable: Some(format!("{error:#}")),
            ..LinuxHdrProbe::default()
        },
    }
}

#[cfg(target_os = "linux")]
fn probe_wayland_inner() -> Result<LinuxHdrProbe> {
    use wayland_client::{
        Connection, Dispatch, Proxy, QueueHandle, WEnum,
        protocol::{wl_output, wl_registry},
    };
    use wayland_protocols::wp::color_management::v1::client::{
        wp_color_management_output_v1, wp_color_manager_v1, wp_image_description_info_v1,
        wp_image_description_v1,
    };

    #[derive(Default)]
    struct State {
        probe: LinuxHdrProbe,
        manager: Option<wp_color_manager_v1::WpColorManagerV1>,
        outputs: Vec<wl_output::WlOutput>,
        infos: Vec<OutputColorDescription>,
        description_failed: Vec<bool>,
        information_done: Vec<bool>,
    }

    impl Dispatch<wl_registry::WlRegistry, ()> for State {
        fn event(
            state: &mut Self,
            registry: &wl_registry::WlRegistry,
            event: wl_registry::Event,
            _: &(),
            _: &Connection,
            qh: &QueueHandle<Self>,
        ) {
            let wl_registry::Event::Global {
                name,
                interface,
                version,
            } = event
            else {
                return;
            };
            if interface == wp_color_manager_v1::WpColorManagerV1::interface().name {
                let version = version.min(3);
                state.probe.color_manager_version = Some(version);
                state.manager = Some(registry.bind(name, version, qh, ()));
            } else if interface == "wp_color_representation_manager_v1" {
                state.probe.color_representation_version = Some(version.min(1));
            } else if interface == "frog_color_management_factory_v1" {
                state.probe.frog_color_manager_version = Some(version);
            } else if interface == wl_output::WlOutput::interface().name {
                state
                    .outputs
                    .push(registry.bind(name, version.min(1), qh, ()));
            }
        }
    }

    impl Dispatch<wp_color_manager_v1::WpColorManagerV1, ()> for State {
        fn event(
            state: &mut Self,
            _: &wp_color_manager_v1::WpColorManagerV1,
            event: wp_color_manager_v1::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            match event {
                wp_color_manager_v1::Event::SupportedFeature { feature } => {
                    if let WEnum::Value(feature) = feature {
                        state.probe.features.push(feature as u32);
                    }
                }
                wp_color_manager_v1::Event::SupportedTfNamed { tf } => {
                    if let WEnum::Value(tf) = tf {
                        state.probe.transfer_functions.push(tf as u32);
                    }
                }
                wp_color_manager_v1::Event::SupportedPrimariesNamed { primaries } => {
                    if let WEnum::Value(primaries) = primaries {
                        state.probe.primaries.push(primaries as u32);
                    }
                }
                _ => {}
            }
        }
    }

    impl Dispatch<wl_output::WlOutput, ()> for State {
        fn event(
            _: &mut Self,
            _: &wl_output::WlOutput,
            _: wl_output::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }

    impl Dispatch<wp_color_management_output_v1::WpColorManagementOutputV1, usize> for State {
        fn event(
            _: &mut Self,
            _: &wp_color_management_output_v1::WpColorManagementOutputV1,
            _: wp_color_management_output_v1::Event,
            _: &usize,
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }

    impl Dispatch<wp_image_description_v1::WpImageDescriptionV1, usize> for State {
        fn event(
            state: &mut Self,
            description: &wp_image_description_v1::WpImageDescriptionV1,
            event: wp_image_description_v1::Event,
            index: &usize,
            _: &Connection,
            qh: &QueueHandle<Self>,
        ) {
            match event {
                wp_image_description_v1::Event::Ready { .. }
                | wp_image_description_v1::Event::Ready2 { .. } => {
                    description.get_information(qh, *index);
                }
                wp_image_description_v1::Event::Failed { .. } => {
                    if let Some(failed) = state.description_failed.get_mut(*index) {
                        *failed = true;
                    }
                }
                _ => {}
            }
        }
    }

    impl Dispatch<wp_image_description_info_v1::WpImageDescriptionInfoV1, usize> for State {
        fn event(
            state: &mut Self,
            _: &wp_image_description_info_v1::WpImageDescriptionInfoV1,
            event: wp_image_description_info_v1::Event,
            index: &usize,
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            if matches!(event, wp_image_description_info_v1::Event::Done) {
                if let Some(done) = state.information_done.get_mut(*index) {
                    *done = true;
                }
                return;
            }
            let Some(info) = state.infos.get_mut(*index) else {
                return;
            };
            match event {
                wp_image_description_info_v1::Event::PrimariesNamed { primaries } => {
                    if let WEnum::Value(primaries) = primaries {
                        info.primaries = Some(primaries as u32);
                    }
                }
                wp_image_description_info_v1::Event::TfNamed { tf } => {
                    if let WEnum::Value(tf) = tf {
                        info.transfer = Some(tf as u32);
                    }
                }
                wp_image_description_info_v1::Event::Luminances {
                    min_lum,
                    max_lum,
                    reference_lum,
                } => {
                    info.min_luminance = Some(min_lum as f32 / 10000.);
                    info.max_luminance = Some(max_lum as f32);
                    info.reference_luminance = Some(reference_lum as f32);
                }
                wp_image_description_info_v1::Event::TargetLuminance { min_lum, max_lum } => {
                    info.target_min_luminance = Some(min_lum as f32 / 10000.);
                    info.target_max_luminance = Some(max_lum as f32);
                }
                wp_image_description_info_v1::Event::IccFile { icc, .. } => {
                    drop(icc);
                }
                _ => {}
            }
        }
    }

    let connection = Connection::connect_to_env().context("connect to Wayland")?;
    let mut queue = connection.new_event_queue::<State>();
    let qh = queue.handle();
    let mut state = State::default();
    let registry = connection.display().get_registry(&qh, ());
    queue
        .roundtrip(&mut state)
        .context("read Wayland globals")?;
    drop(registry);

    let Some(manager) = state.manager.clone() else {
        return Ok(state.probe);
    };
    // The manager's support events arrive after binding, on the next roundtrip.
    queue
        .roundtrip(&mut state)
        .context("read color-manager features")?;

    let mut color_outputs = Vec::new();
    let mut descriptions = Vec::new();
    for index in 0..state.outputs.len() {
        state.infos.push(OutputColorDescription::default());
        state.description_failed.push(false);
        state.information_done.push(false);
        let output = state.outputs[index].clone();
        let color_output = manager.get_output(&output, &qh, index);
        descriptions.push(color_output.get_image_description(&qh, index));
        color_outputs.push(color_output);
    }
    // Output descriptions are asynchronous, and their information objects are
    // created only after a ready event. One sync roundtrip therefore cannot
    // cover the whole chain. Bound the probe so a compositor that never
    // finishes a description still fails closed to SDR rather than hanging the
    // viewer action.
    for _ in 0..6 {
        queue
            .roundtrip(&mut state)
            .context("read output color description")?;
        if (0..state.infos.len())
            .all(|index| state.information_done[index] || state.description_failed[index])
        {
            break;
        }
    }
    for color_output in color_outputs {
        color_output.destroy();
    }
    for description in descriptions {
        description.destroy();
    }
    state.probe.outputs = state
        .infos
        .into_iter()
        .zip(state.information_done)
        .filter_map(|(info, done)| done.then_some(info))
        .collect();
    Ok(state.probe)
}
