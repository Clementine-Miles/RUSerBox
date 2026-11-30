const MAX_PARAMETERS: usize = 16;
const MAX_SUBPARAMETERS: usize = 16;
const MAX_MARKERS: usize = 4;

/// One semicolon-delimited control parameter and its colon-delimited fields.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Parameter {
    /// An omitted field and an explicit zero can have different meanings.
    pub value: Option<u32>,
    subparameters: [Option<u32>; MAX_SUBPARAMETERS],
    subparameter_count: usize,
}

impl Parameter {
    pub fn subparameters(&self) -> &[Option<u32>] {
        &self.subparameters[..self.subparameter_count]
    }
}

/// The parsed header of an ESC, CSI, or DCS sequence.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Sequence<'a> {
    pub private: Option<u8>,
    pub parameters: &'a [Parameter],
    pub intermediates: &'a [u8],
    pub final_byte: u8,
}

#[derive(Default)]
pub(super) struct Header {
    private: Option<u8>,
    parameters: [Parameter; MAX_PARAMETERS],
    parameter_count: usize,
    intermediates: [u8; MAX_MARKERS],
    intermediate_count: usize,
}

impl Header {
    pub(super) fn clear(&mut self) {
        self.private = None;
        self.parameter_count = 0;
        self.intermediate_count = 0;
    }

    pub(super) fn sequence(&self, final_byte: u8) -> Sequence<'_> {
        Sequence {
            private: self.private,
            parameters: &self.parameters[..self.parameter_count],
            intermediates: &self.intermediates[..self.intermediate_count],
            final_byte,
        }
    }

    pub(super) fn set_private(&mut self, byte: u8) {
        self.private = Some(byte);
    }

    pub(super) fn collect_intermediate(&mut self, byte: u8) -> bool {
        if self.intermediate_count + usize::from(self.private.is_some()) == MAX_MARKERS {
            return false;
        }
        self.intermediates[self.intermediate_count] = byte;
        self.intermediate_count += 1;
        true
    }

    pub(super) fn push_parameter_byte(&mut self, byte: u8) -> bool {
        if self.parameter_count == 0 {
            self.start_parameter();
        }
        if byte == b';' {
            return self.start_parameter();
        }

        let parameter = &mut self.parameters[self.parameter_count - 1];
        if byte == b':' {
            return parameter.start_subparameter();
        }

        let target = match parameter.subparameter_count {
            0 => &mut parameter.value,
            count => &mut parameter.subparameters[count - 1],
        };
        let digit = u32::from(byte - b'0');
        let Some(value) = target
            .unwrap_or(0)
            .checked_mul(10)
            .and_then(|value| value.checked_add(digit))
        else {
            return false;
        };
        *target = Some(value);
        true
    }

    fn start_parameter(&mut self) -> bool {
        let Some(parameter) = self.parameters.get_mut(self.parameter_count) else {
            return false;
        };
        parameter.value = None;
        parameter.subparameter_count = 0;
        self.parameter_count += 1;
        true
    }
}

impl Parameter {
    fn start_subparameter(&mut self) -> bool {
        let Some(field) = self.subparameters.get_mut(self.subparameter_count) else {
            return false;
        };
        *field = None;
        self.subparameter_count += 1;
        true
    }
}
