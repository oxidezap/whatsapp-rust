use super::{RegistrationForm, RegistrationWireError};
use crate::mobile::RegistrationConsentRequirement;

/// A user-supplied year or calendar date. The value has no Debug or serde
/// implementation because it contains personal data.
pub struct RegistrationBirthDate {
    year: u16,
    month_day: Option<(u8, u8)>,
}

impl RegistrationBirthDate {
    pub fn year(year: u16) -> Result<Self, RegistrationWireError> {
        if !(1..=9999).contains(&year) {
            return Err(RegistrationWireError::InvalidField("birth year"));
        }
        Ok(Self {
            year,
            month_day: None,
        })
    }

    pub fn date(year: u16, month: u8, day: u8) -> Result<Self, RegistrationWireError> {
        let mut date = Self::year(year)?;
        let days = match month {
            4 | 6 | 9 | 11 => 30,
            2 if year.is_multiple_of(4)
                && (!year.is_multiple_of(100) || year.is_multiple_of(400)) =>
            {
                29
            }
            2 => 28,
            1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
            _ => 0,
        };
        if !(1..=days).contains(&day) {
            return Err(RegistrationWireError::InvalidField("birth date"));
        }
        date.month_day = Some((month, day));
        Ok(date)
    }

    fn encode(&self, form: &mut RegistrationForm) -> Result<(), RegistrationWireError> {
        let year = self.year;
        let date = zeroize::Zeroizing::new(match self.month_day {
            Some((month, day)) => format!("{year:04}-{month:02}-{day:02}"),
            None => format!("{year:04}"),
        });
        form.push_wire("dob", &date)
    }
}

/// Android app store age status in the `/consent` form.
#[derive(Debug, Clone, Copy, PartialEq, Eq, crate::WireEnum)]
#[non_exhaustive]
pub enum RegistrationAppStoreAgeStatus {
    #[wire = "verified"]
    Verified,
    #[wire = "declared"]
    Declared,
    #[wire = "supervised"]
    Supervised,
    #[wire = "supervised_approval_pending"]
    SupervisedApprovalPending,
    #[wire = "supervised_approval_denied"]
    SupervisedApprovalDenied,
    #[wire = "unknown"]
    Unknown,
}

/// Values returned by the host's Android app store integration. Keep the
/// install ID and other user data private. The SDK does not obtain or verify
/// platform age signals.
pub struct RegistrationAppStoreAgeSignal<'a> {
    status: RegistrationAppStoreAgeStatus,
    lower_bound: Option<u16>,
    upper_bound: Option<u16>,
    last_approval_date: Option<&'a str>,
    install_id: Option<&'a str>,
}

#[bon::bon]
impl<'a> RegistrationAppStoreAgeSignal<'a> {
    #[builder(start_fn = builder, finish_fn = build)]
    pub fn new(
        status: RegistrationAppStoreAgeStatus,
        lower_bound: Option<u16>,
        upper_bound: Option<u16>,
        last_approval_date: Option<&'a str>,
        install_id: Option<&'a str>,
    ) -> Result<Self, RegistrationWireError> {
        if matches!((lower_bound, upper_bound), (Some(lower), Some(upper)) if lower > upper)
            || [last_approval_date, install_id]
                .into_iter()
                .flatten()
                .any(|value| {
                    value.is_empty() || value.len() > 256 || value.chars().any(char::is_control)
                })
        {
            return Err(RegistrationWireError::InvalidField(
                "Android app store age signal",
            ));
        }
        Ok(Self {
            status,
            lower_bound,
            upper_bound,
            last_approval_date,
            install_id,
        })
    }

    fn encode(&self, form: &mut RegistrationForm) -> Result<(), RegistrationWireError> {
        form.push_wire("android_age_status", self.status.as_str())?;
        for (key, value) in [
            ("age_lower_bound", self.lower_bound),
            ("age_upper_bound", self.upper_bound),
        ] {
            if let Some(value) = value {
                form.push_wire(key, &value.to_string())?;
            }
        }
        for (key, value) in [
            ("android_last_approval_date", self.last_approval_date),
            ("android_install_id", self.install_id),
        ] {
            if let Some(value) = value {
                form.push_form_text(key, value)?;
            }
        }
        Ok(())
    }
}

/// An explicit user answer or platform-provided evidence. Do not log, persist or
/// derive an answer from the server's requirement. SDK callers construct the
/// answer through their pending consent request.
#[non_exhaustive]
pub enum RegistrationConsentAnswer<'a> {
    DateOfBirth(RegistrationBirthDate),
    AppStoreAge(RegistrationAppStoreAgeSignal<'a>),
}

impl RegistrationConsentAnswer<'_> {
    pub(crate) fn requirement(&self) -> RegistrationConsentRequirement {
        match self {
            Self::DateOfBirth(_) => RegistrationConsentRequirement::DateOfBirth,
            Self::AppStoreAge(_) => RegistrationConsentRequirement::AppStoreAge,
        }
    }

    pub(crate) fn fields(&self) -> Result<RegistrationForm, RegistrationWireError> {
        let mut form = RegistrationForm::new();
        match self {
            Self::DateOfBirth(date) => {
                form.push_wire("context", "dob")?;
                date.encode(&mut form)?;
            }
            Self::AppStoreAge(signal) => {
                form.push_wire("context", "app_store_age")?;
                signal.encode(&mut form)?;
            }
        }
        Ok(form)
    }
}
