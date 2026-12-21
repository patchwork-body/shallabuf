use jose::verifying::VerifyError;
use protocol::StatusCode;

use crate::auth::session::RenewError;

/// An error the client is told about, by its [`StatusCode`].
pub(crate) trait ToStatusCode {
    fn to_status_code(&self) -> StatusCode;
}

impl ToStatusCode for VerifyError {
    fn to_status_code(&self) -> StatusCode {
        match self {
            Self::Expired => StatusCode::TokenExpired,
            Self::UnknownKey => StatusCode::UnknownKey,
            Self::NoKid | Self::Invalid(_) => StatusCode::InvalidToken,
        }
    }
}

impl ToStatusCode for RenewError {
    fn to_status_code(&self) -> StatusCode {
        match self {
            Self::Verify(e) => e.to_status_code(),
            Self::SubjectChanged => StatusCode::InvalidToken,
        }
    }
}

#[cfg(test)]
mod tests {
    use jose::verifying::VerifyError;
    use jsonwebtoken::errors::ErrorKind;
    use protocol::StatusCode;

    use super::ToStatusCode;
    use crate::auth::session::RenewError;

    #[test]
    fn verify_errors_map_to_their_codes() {
        for (e, error) in [
            (VerifyError::Expired, StatusCode::TokenExpired),
            (VerifyError::UnknownKey, StatusCode::UnknownKey),
            (VerifyError::NoKid, StatusCode::InvalidToken),
            (
                VerifyError::Invalid(ErrorKind::InvalidSignature.into()),
                StatusCode::InvalidToken,
            ),
        ] {
            assert_eq!(e.to_status_code(), error, "{e}");
        }
    }

    #[test]
    fn renew_errors_map_to_their_codes() {
        assert_eq!(
            RenewError::Verify(VerifyError::Expired).to_status_code(),
            StatusCode::TokenExpired
        );
        assert_eq!(
            RenewError::SubjectChanged.to_status_code(),
            StatusCode::InvalidToken
        );
    }
}
